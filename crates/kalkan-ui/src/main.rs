//! Kalkan Monitor — UI app (sidebar shell, light theme).
//!
//! New UI, decoupled from the core: consumes `kalkan-core` (sensors + protocol)
//! and shows CPU/temperature/fan in real time, and lets the user choose which
//! source feeds each of the 3 fields of the cooler's display, with a preview.
//!
//! The preview's clamp/rounding math lives here (not in Slint) so it matches
//! exactly what `kalkan-core` serializes into the frame.

// In release, a windowed app (no console behind it); in debug the console stays, for logs.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::Arc;
use std::time::Duration;

use kalkan_core::{
    available_serial_ports, default_source, fan_options, load_text, select_fan, select_temp, temp_options,
    CoolerModel, FanSource, Fields, Firmware, MaxTracker, Reading, Settings, same_layout, SourceOption, TempSource,
    Wanted,
};
use slint::{ComponentHandle, Model, SharedString, Timer, VecModel};

mod autostart;
mod elevation;
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
mod instance;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
mod tray;
mod update;
mod worker;

slint::include_modules!();

thread_local! {
    /// Pushes the latest reading into the window (selectors, dashboard,
    /// preview). Set once on the UI thread; called by the 1 s timer while the
    /// window is visible and by `show` right after the window comes back from
    /// the tray, so it never shows stale data.
    static REFRESH_UI: RefCell<Option<Box<dyn Fn()>>> = RefCell::new(None);
    /// Puts the sensor source in light mode while the window is hidden or
    /// minimized (only what the chosen sources need is polled) and in full
    /// mode while it is visible (complete sensor lists). Called by the 1 s
    /// timer and by `show`, so polling resumes as the window comes back.
    static SYNC_SENSOR_MODE: RefCell<Option<Box<dyn Fn()>>> = RefCell::new(None);
}

/// Runs [`REFRESH_UI`] (UI thread only).
fn refresh_ui() {
    REFRESH_UI.with(|r| {
        if let Some(f) = r.borrow().as_ref() {
            f();
        }
    });
}

/// Runs [`SYNC_SENSOR_MODE`] (UI thread only).
fn sync_sensor_mode() {
    SYNC_SENSOR_MODE.with(|r| {
        if let Some(f) = r.borrow().as_ref() {
            f();
        }
    });
}

/// Map of the sources chosen for each display field. Temperature and fan hold
/// the actual choice (a sensor id survives the sensor list changing); the
/// usage field is still an index into its ComboBox.
#[derive(Clone, Default)]
struct Mapping {
    temp: TempSource,
    fan: FanSource,
    load: usize,
    /// Memory of Max CPU/GPU between readings (see `MaxTracker`).
    max: MaxTracker,
}

/// Options currently shown in the temperature and fan selectors, with the
/// models bound to the UI.
struct Options {
    temp: Vec<SourceOption<TempSource>>,
    fan: Vec<SourceOption<FanSource>>,
    temp_model: Rc<VecModel<SourceItem>>,
    fan_model: Rc<VecModel<SourceItem>>,
    load_model: Rc<VecModel<SourceItem>>,
    /// Nothing pushed to the selectors yet.
    first: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            temp: Vec::new(),
            fan: Vec::new(),
            temp_model: Rc::new(VecModel::default()),
            fan_model: Rc::new(VecModel::default()),
            load_model: Rc::new(VecModel::default()),
            first: true,
        }
    }
}

/// UI rows for a list of options; a group header is flagged on the first row
/// of each group.
fn rows<S>(opts: &[SourceOption<S>]) -> Vec<SourceItem> {
    let mut prev = "";
    opts.iter()
        .map(|o| {
            let header = !o.group.is_empty() && o.group != prev;
            prev = &o.group;
            SourceItem {
                primary: o.primary.as_str().into(),
                secondary: o.secondary.as_str().into(),
                group: o.group.as_str().into(),
                value: o.value_text.as_str().into(),
                header,
            }
        })
        .collect()
}

/// Brings a model in line with new options. When only the live values changed
/// the rows are updated in place, so an open popup keeps its scroll position
/// and stays open; the model is only rebuilt when the set of entries changes.
fn sync_model<S: PartialEq>(
    model: &VecModel<SourceItem>,
    old: &[SourceOption<S>],
    new: &[SourceOption<S>],
    rebuild: bool,
) {
    let new_rows = rows(new);
    if rebuild || !same_layout(old, new) {
        model.set_vec(new_rows);
        return;
    }
    for (i, (o, n)) in old.iter().zip(new).enumerate() {
        if o.value_text != n.value_text {
            model.set_row_data(i, new_rows[i].clone());
        }
    }
}

/// Pushes the current options into the selectors, keeping each selection.
///
/// The selected index follows the chosen source (a sensor id), not a position
/// that shifts as sensors appear.
fn refresh_options(ui: &AppWindow, m: &Mapping, opts: &mut Options, r: &Reading) {
    let temp = temp_options(r, &m.temp, &m.max);
    let fan = fan_options(r, &m.fan);
    if opts.first {
        ui.set_temp_sources(opts.temp_model.clone().into());
        ui.set_fan_sources(opts.fan_model.clone().into());
        ui.set_load_sources(opts.load_model.clone().into());
    }
    let load = load_rows(r);
    if opts.load_model.row_count() == load.len() {
        for (i, row) in load.into_iter().enumerate() {
            if opts.load_model.row_data(i).map_or(true, |o| o.value != row.value) {
                opts.load_model.set_row_data(i, row);
            }
        }
    } else {
        opts.load_model.set_vec(load);
    }
    sync_model(&opts.temp_model, &opts.temp, &temp, opts.first);
    sync_model(&opts.fan_model, &opts.fan, &fan, opts.first);
    ui.set_temp_source_index(temp.iter().position(|o| o.source == m.temp).unwrap_or(0) as i32);
    ui.set_fan_source_index(fan.iter().position(|o| o.source == m.fan).unwrap_or(0) as i32);
    opts.temp = temp;
    opts.fan = fan;
    opts.first = false;
}

/// Rows of the usage selector (no secondary text), each with its live value.
fn load_rows(r: &Reading) -> Vec<SourceItem> {
    ["CPU usage", "RAM usage", "GPU · no backend"]
        .iter()
        .enumerate()
        .map(|(idx, name)| SourceItem {
            primary: (*name).into(),
            secondary: SharedString::default(),
            group: SharedString::default(),
            value: load_text(load_value(r, idx)).into(),
            header: false,
        })
        .collect()
}

// -- source selection per field (index → reading value) -----------------------

fn temp_value(r: &Reading, src: &TempSource, max: &MaxTracker) -> Option<f32> {
    select_temp(src, r, max)
}

fn fan_value(r: &Reading, src: &FanSource) -> Option<u32> {
    select_fan(src, r)
}

fn load_value(r: &Reading, idx: usize) -> Option<f32> {
    match idx {
        0 => Some(r.cpu_load), // CPU usage
        1 => Some(r.ram_load), // RAM usage
        _ => None,             // GPU: no backend
    }
}

// -- levels (normal / warning / critical) for the dashboard -------------------

fn level(value: f32, warn: f32, crit: f32) -> i32 {
    if value >= crit { 2 } else if value >= warn { 1 } else { 0 }
}

fn update_dashboard(ui: &AppWindow, m: &Mapping, r: &Reading) {
    // CPU
    ui.set_cpu_load(r.cpu_load);
    ui.set_cpu_load_str(format!("{:.0}", r.cpu_load).into());
    let cl = level(r.cpu_load, 70.0, 90.0);
    ui.set_cpu_level(cl);
    ui.set_cpu_state(match cl { 2 => "Critical", 1 => "High", _ => "Normal" }.into());

    // Temperature (the source chosen for the display)
    match temp_value(r, &m.temp, &m.max) {
        Some(t) => {
            ui.set_cpu_temp_str(format!("{t:.0}").into());
            ui.set_temp_fraction((t / 100.0).clamp(0.0, 1.0));
            let tl = level(t, 60.0, 80.0);
            ui.set_temp_level(tl);
            ui.set_temp_state(match tl { 2 => "Critical", 1 => "Hot", _ => "Normal" }.into());
        }
        None => {
            ui.set_cpu_temp_str("--".into());
            ui.set_temp_fraction(0.0);
            ui.set_temp_level(0);
            ui.set_temp_state("No reading".into());
        }
    }

    // Fan (the source chosen for the display)
    match fan_value(r, &m.fan) {
        Some(f) => {
            ui.set_fan_str(format!("{f}").into());
            ui.set_fan_fraction((f as f32 / 3000.0).clamp(0.0, 1.0));
            ui.set_fan_state("Normal".into());
        }
        None => {
            ui.set_fan_str("--".into());
            ui.set_fan_fraction(0.0);
            ui.set_fan_state("No sensor on this platform".into());
        }
    }
}

fn update_display(ui: &AppWindow, m: &Mapping, r: &Reading, frame_index: i32, sending: bool) {
    // --- temperature field (byte 0..255) ---
    match temp_value(r, &m.temp, &m.max) {
        Some(t) => {
            let out = t.round().clamp(0.0, 255.0) as i32;
            let sat = t > 255.0 || t < 0.0;
            ui.set_prev_temp(format!("{out}").into());
            ui.set_temp_sends(
                if sat { format!("Sends: {out} (saturated)") } else { format!("Sends: {out} (0–255)") }.into(),
            );
            ui.set_temp_sends_warn(sat);
        }
        None => {
            ui.set_prev_temp("--".into());
            ui.set_temp_sends("Sends: 0 · no source on this platform".into());
            ui.set_temp_sends_warn(true);
        }
    }

    // --- fan field (2 bytes, 0..65535) ---
    match fan_value(r, &m.fan) {
        Some(f) => {
            let out = f.min(0xFFFF) as i32;
            let sat = f > 0xFFFF;
            ui.set_prev_fan(format!("{out}").into());
            ui.set_fan_sends(
                if sat { format!("Sends: {out} (saturated)") } else { format!("Sends: {out} (0–65535)") }.into(),
            );
            ui.set_fan_sends_warn(sat);
        }
        None => {
            ui.set_prev_fan("--".into());
            ui.set_fan_sends("Sends: 0 · no source on this platform".into());
            ui.set_fan_sends_warn(true);
        }
    }

    // --- usage % field (byte, clamp 0..100) ---
    match load_value(r, m.load) {
        Some(l) => {
            let out = l.round().clamp(0.0, 100.0) as i32;
            ui.set_prev_load(format!("{out}").into());
            ui.set_load_sends(format!("Sends: {out} (0–100)").into());
            ui.set_load_sends_warn(false);
        }
        None => {
            ui.set_prev_load("--".into());
            ui.set_load_sends("Sends: 0 · no source on this platform".into());
            ui.set_load_sends_warn(true);
        }
    }

    ui.set_prev_frame_index(frame_index);
    ui.set_prev_sending(sending);
}

/// The values sent to the display, converted exactly as the preview shows them
/// (`update_display`); `kalkan-core` serializes them into the frame.
fn display_fields(m: &Mapping, r: &Reading) -> Fields {
    let temp = temp_value(r, &m.temp, &m.max).map(|t| t.round().clamp(0.0, 255.0) as u8).unwrap_or(0);
    let fan = fan_value(r, &m.fan).map(|f| f.min(0xFFFF) as u16).unwrap_or(0);
    let load = load_value(r, m.load).map(|l| l.round().clamp(0.0, 100.0) as u8).unwrap_or(0);
    Fields { temp, fan, load }
}

/// The sensors the display needs with the mapping `m`, for a source that can
/// skip the rest while the window is hidden.
fn display_wanted(m: &Mapping) -> Wanted {
    Wanted {
        ids: match &m.temp {
            TempSource::Sensor(id) => vec![id.clone()],
            _ => Vec::new(),
        },
        gpu: m.temp == TempSource::MaxCpuGpu,
    }
}

/// Short firmware text for the sidebar ("Firmware 1.3").
fn firmware_short(fw: Firmware) -> String {
    match fw {
        Firmware::V1_2 => format!("Firmware {fw} · experimental"),
        Firmware::V1_3 => format!("Firmware {fw}"),
    }
}

/// Fills the firmware texts (sidebar, device card) for `fw`.
fn show_firmware(ui: &AppWindow, fw: Firmware, label: String) {
    ui.set_firmware_label(label.into());
    ui.set_firmware_hint(fw.models_hint().into());
    ui.set_firmware_short(firmware_short(fw).into());
    ui.set_firmware_v1_2(fw == Firmware::V1_2);
}

/// Describes a firmware 1.2 HID candidate found at startup (enumeration only:
/// the device is opened, and its handshake run, on the worker thread).
fn show_hid_device(ui: &AppWindow, d: &kalkan_core::v1_2::HidDeviceInfo) {
    ui.set_device_label(d.product.clone().unwrap_or_else(|| "Kalkan SmartMonitor 1.2".into()).into());
    ui.set_device_detail(
        format!("VID {:#06x}  ·  PID {:#06x}  ·  HID", d.vendor_id, d.product_id).into(),
    );
    if let Some(pr) = d.profile() {
        show_firmware(
            ui,
            pr.firmware,
            format!("Firmware {} · {} · {:04x}:{:04x}", pr.firmware, pr.bus.label(), pr.vid, pr.pid),
        );
    }
}

/// Shows a status reported by the device worker (runs on the UI thread).
fn apply_status(ui: &AppWindow, s: &worker::Status) {
    ui.set_conn_state(match s.conn {
        worker::Conn::Connected => ConnState::Connected,
        worker::Conn::Disconnected => ConnState::Disconnected,
        worker::Conn::Error => ConnState::Error,
    });
    if let Some(e) = &s.error {
        ui.set_hid_error(e.as_str().into());
    }
    // The device actually opened. When the startup discovery already
    // described this firmware its (more detailed) texts stay; otherwise (the
    // cooler was plugged in after launch, or it is another firmware) they come
    // from the connected device.
    if let Some(o) = &s.opened {
        if ui.get_firmware_short().as_str() != firmware_short(o.firmware) {
            ui.set_device_label(format!("Kalkan SmartMonitor {}", o.firmware).into());
            ui.set_device_detail(o.description.as_str().into());
            show_firmware(ui, o.firmware, format!("Firmware {} · {}", o.firmware, o.description));
        }
    }
}

fn main() -> anyhow::Result<()> {
    // `--update` is the short-lived updater the tray starts (not the app): it
    // must run before the single-instance check and the elevation below.
    #[cfg(windows)]
    if let Some(code) = update::run_if_requested() {
        std::process::exit(code);
    }

    // winit needs this thread to be an STA (OleInitialize) when it creates the
    // window, but sysinfo's WMI access (inside `default_source()`) would
    // initialize COM as MTA first and make that fail. Claim STA up front; the
    // later sysinfo attempt then fails gracefully (temps come from the sidecar
    // or HWiNFO on Windows anyway).
    #[cfg(windows)]
    {
        #[link(name = "ole32")]
        extern "system" {
            fn OleInitialize(reserved: *mut core::ffi::c_void) -> i32;
        }
        // SAFETY: plain FFI call with the required null argument; the result
        // is ignored on purpose (S_FALSE just means already initialized).
        unsafe {
            OleInitialize(core::ptr::null_mut());
        }
    }

    // Already running (e.g. hidden in the tray)? Bring it up instead. Checked
    // before elevating, so reopening never shows a UAC prompt.
    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    if instance::signal_existing() {
        return Ok(());
    }

    // Windows: relaunch elevated (UAC) and exit before any window, tray icon or
    // instance lock exists, so the elevated copy can claim them. A declined
    // prompt runs degraded, with a warning in the UI.
    let elev = elevation::ensure();
    if elev == elevation::Outcome::Relaunched {
        return Ok(());
    }
    let start_hidden = std::env::args().any(|a| a == autostart::TRAY_ARG);
    let ui = AppWindow::new()?;
    ui.set_not_elevated(elev == elevation::Outcome::Degraded);

    // The software renderer repaints only what changed, but Windows clears the
    // window's buffer on minimize, so restoring left it mostly transparent.
    // Dirty the whole window when it is restored or resized.
    {
        use slint::winit_030::{winit::event::WindowEvent, EventResult, WinitWindowAccessor};
        let ui_w = ui.as_weak();
        ui.window().on_winit_window_event(move |_, ev| {
            if matches!(ev, WindowEvent::Resized(_) | WindowEvent::Occluded(false)) {
                if let Some(ui) = ui_w.upgrade() {
                    ui.set_repaint_kick(!ui.get_repaint_kick());
                }
            }
            EventResult::Propagate
        });
    }

    // Brings the window back (from the tray or from a second instance); safe
    // to call from any thread.
    let show = {
        let ui_w = ui.as_weak();
        move || {
            let _ = ui_w.upgrade_in_event_loop(|ui| {
                // The timer skips the UI while the window is hidden: catch up
                // before it is drawn.
                refresh_ui();
                let _ = ui.show();
                ui.window().set_minimized(false);
                // Back to full polling right away, so the selectors are
                // complete within a second (until then they show the last
                // full list, see `Planner::merge` in kalkan-core).
                sync_sensor_mode();
                // A background app keeps its window behind the others otherwise.
                #[cfg(target_os = "macos")]
                macos::activate();
            });
        }
    };
    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    instance::listen(show.clone());

    // "Start with the operating system" (reflects the real OS registration).
    // On the first run it is enabled by default, once (see `autostart::first_run_default`).
    let mut saved = Settings::load();
    if let Some(r) = autostart::first_run_default(saved.autostart_default_applied) {
        if let Some(e) = r.error {
            ui.set_autostart_error(e.into());
        }
        if r.mark_applied {
            saved.autostart_default_applied = true;
            if let Err(e) = saved.save() {
                eprintln!("could not save settings: {e}");
            }
        }
    }
    let autostart_applied = saved.autostart_default_applied;
    ui.set_autostart(autostart::is_enabled());
    {
        let ui_w = ui.as_weak();
        ui.on_autostart_toggled(move |on| {
            let Some(ui) = ui_w.upgrade() else { return };
            match autostart::set_enabled(on) {
                Ok(()) => ui.set_autostart_error("".into()),
                Err(e) => ui.set_autostart_error(e.to_string().into()),
            }
            ui.set_autostart(autostart::is_enabled());
        });
    }

    // Updates (Windows installer builds): the options page, and the timer that
    // starts `--update` once a day (see `update::launcher`). Kept alive until
    // the event loop ends.
    #[cfg(windows)]
    let launcher = {
        let launcher = update::launcher::Launcher::new();
        let dir = update::options::app_dir();
        let opts = update::options::load_options(&dir);
        let can_check = update::can_check();
        ui.set_update_supported(true);
        ui.set_update_can_check(can_check);
        ui.set_app_version(update::release::version_text(update::release::current()).into());
        ui.set_check_updates(opts.check_updates);
        ui.set_auto_update(opts.auto_update);
        launcher.set_enabled(can_check && opts.check_updates);
        {
            let (launcher, dir) = (launcher.clone(), dir.clone());
            ui.on_update_options_changed(move |check_updates, auto_update| {
                let opts = update::options::Options { check_updates, auto_update };
                if let Err(e) = update::options::save_options(&dir, &opts) {
                    eprintln!("could not save the update options: {e}");
                }
                launcher.set_enabled(update::can_check() && check_updates);
            });
        }
        {
            let launcher = launcher.clone();
            ui.on_check_now(move || launcher.check_now());
        }
        launcher
    };

    // Test shortcut: KALKAN_PAGE=0|1|2|3 opens straight on a screen (default 1, Display).
    if let Ok(p) = std::env::var("KALKAN_PAGE") {
        ui.set_active_page(p.parse().unwrap_or(1));
    }

    // The temperature and fan lists are filled from the sensors as they appear
    // (see `refresh_options`), as is the fixed usage list.

    // Best-effort discovery of the display: the 1.3 one on the serial ports
    // (VID/PID), else a 1.2 HID candidate (enumerated only when no 1.3 port
    // exists, like `kalkan_core::find`).
    match available_serial_ports() {
        Ok(ports) => {
            if let Some(d) = ports.iter().find(|p| p.is_display()) {
                ui.set_device_label(
                    d.product.clone().unwrap_or_else(|| "Kalkan SmartMonitor 1.3".into()).into(),
                );
                ui.set_device_detail(
                    format!(
                        "{}  ·  VID {:#06x}  ·  PID {:#06x}  ·  serial",
                        d.port_name,
                        d.vendor_id.unwrap_or(0),
                        d.product_id.unwrap_or(0),
                    )
                    .into(),
                );
                if let Some(pr) = d.profile() {
                    ui.set_firmware_label(
                        format!(
                            "Firmware {} · {} · {} · {:04x}:{:04x}",
                            pr.firmware,
                            pr.bus.label(),
                            d.port_name,
                            pr.vid,
                            pr.pid,
                        )
                        .into(),
                    );
                    ui.set_firmware_hint(pr.firmware.models_hint().into());
                    ui.set_firmware_short(firmware_short(pr.firmware).into());
                }
                ui.set_conn_state(ConnState::Disconnected); // Connected only after the port is opened
            } else if let Some(d) =
                kalkan_core::v1_2::find_candidates().ok().and_then(|c| c.into_iter().next())
            {
                show_hid_device(&ui, &d);
                ui.set_conn_state(ConnState::Disconnected); // Connected only after the handshake
            } else {
                ui.set_device_label("No display recognized".into());
                ui.set_device_detail("Plug in the cooler and run `kalkan list`".into());
                ui.set_conn_state(ConnState::Disconnected);
            }
        }
        Err(e) => {
            ui.set_device_label("Serial unavailable".into());
            ui.set_hid_error(format!("Serial unavailable: {e}").into());
            ui.set_conn_state(ConnState::Error);
        }
    }

    // State shared between the timer and the slot-change callback.
    // The saved choices (Auto/Auto when there is no usable settings file).
    let mapping = Rc::new(RefCell::new(Mapping {
        temp: saved.temp_source,
        fan: saved.fan_source,
        load: 0,
        max: MaxTracker::default(),
    }));
    // Cooler model the preview mimics (cosmetic; persisted with the sources).
    let model = Rc::new(Cell::new(saved.cooler_model));
    ui.set_model_index(if saved.cooler_model == CoolerModel::DeltaV2 { 1 } else { 0 });
    {
        let (map, model) = (mapping.clone(), model.clone());
        ui.on_model_changed(move |index| {
            model.set(if index == 1 { CoolerModel::DeltaV2 } else { CoolerModel::Alpha });
            let m = map.borrow();
            let s = Settings {
                temp_source: m.temp.clone(),
                fan_source: m.fan.clone(),
                cooler_model: model.get(),
                autostart_default_applied: autostart_applied,
            };
            if let Err(e) = s.save() {
                eprintln!("could not save settings: {e}");
            }
        });
    }
    let options = Rc::new(RefCell::new(Options::default()));
    refresh_options(&ui, &mapping.borrow(), &mut options.borrow_mut(), &Reading::default());
    let last = Rc::new(RefCell::new(Reading::default()));
    let frame = Rc::new(RefCell::new(0i32));

    // Callback: the user changed a field's source → recompute the preview right away.
    {
        let (ui_w, map, lastr, framr, opts, model) = (
            ui.as_weak(),
            mapping.clone(),
            last.clone(),
            frame.clone(),
            options.clone(),
            model.clone(),
        );
        ui.on_slot_changed(move |slot, index| {
            let index = index.max(0) as usize;
            {
                let mut m = map.borrow_mut();
                let o = opts.borrow();
                match slot {
                    0 => {
                        if let Some(x) = o.temp.get(index) {
                            m.temp = x.source.clone();
                        }
                    }
                    1 => {
                        if let Some(x) = o.fan.get(index) {
                            m.fan = x.source.clone();
                        }
                    }
                    _ => m.load = index,
                }
                if slot < 2 {
                    let s = Settings {
                        temp_source: m.temp.clone(),
                        fan_source: m.fan.clone(),
                        cooler_model: model.get(),
                        autostart_default_applied: autostart_applied,
                    };
                    if let Err(e) = s.save() {
                        eprintln!("could not save settings: {e}");
                    }
                }
            }
            if let Some(ui) = ui_w.upgrade() {
                let sending = ui.get_conn_state() == ConnState::Connected;
                update_display(&ui, &map.borrow(), &lastr.borrow(), *framr.borrow(), sending);
                update_dashboard(&ui, &map.borrow(), &lastr.borrow());
            }
        });
    }

    // First sample (discarded — sysinfo needs two for the CPU %).
    let source = Rc::new(RefCell::new(default_source()));
    let _ = source.borrow_mut().read();

    // Fixed 1 s interval, same as the original app (no frequency selector:
    // the PC → display cadence is always the same).
    let timer = Timer::default();
    {
        let (ui_w, mapping, last, frame, options) =
            (ui.as_weak(), mapping.clone(), last.clone(), frame.clone(), options.clone());
        let refresh: Box<dyn Fn()> = Box::new(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let (m, r) = (mapping.borrow(), last.borrow());
            refresh_options(&ui, &m, &mut options.borrow_mut(), &r);
            update_dashboard(&ui, &m, &r);
            let sending = ui.get_conn_state() == ConnState::Connected;
            update_display(&ui, &m, &r, *frame.borrow(), sending);
        });
        REFRESH_UI.with(|r| *r.borrow_mut() = Some(refresh));
    }
    {
        let (ui_w, source, mapping) = (ui.as_weak(), source.clone(), mapping.clone());
        let sync: Box<dyn Fn()> = Box::new(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let hidden = !ui.window().is_visible() || ui.window().is_minimized();
            let m = mapping.borrow();
            source.borrow_mut().set_light(hidden, &m.temp, &m.fan);
        });
        SYNC_SENSOR_MODE.with(|r| *r.borrow_mut() = Some(sync));
    }
    {
        let (ui_w, source, mapping, last, frame) =
            (ui.as_weak(), source.clone(), mapping.clone(), last.clone(), frame.clone());
        // The device lives on its own thread, so blocking port I/O stays out of
        // this timer: only plain values go over, and results come back through
        // a weak handle, applied on the UI thread.
        // Frame counter of the last frame the device worker sent, for firmware
        // that has one (1.2); -1 when there is none (1.3, or not connected) and
        // the preview keeps its own counter.
        let device_index = Arc::new(AtomicI32::new(-1));
        let device = {
            let (ui_w, index) = (ui.as_weak(), device_index.clone());
            worker::Worker::spawn(move |status| {
                let i = match (status.conn, status.index) {
                    (worker::Conn::Connected, Some(i)) => i as i32,
                    _ => -1,
                };
                index.store(i, Ordering::Relaxed);
                let _ = ui_w.upgrade_in_event_loop(move |ui| apply_status(&ui, &status));
            })
        };
        timer.start(
            slint::TimerMode::Repeated,
            Duration::from_millis(1000),
            move || {
                // Hidden in the tray or minimized: nobody sees the dashboard,
                // so the sources may read just what feeds the display, and the
                // UI work below is skipped. Decided before reading, so the
                // first tick after it reappears already has the full list.
                let ui = ui_w.upgrade();
                let visible = ui.as_ref().is_some_and(|ui| ui.window().is_visible() && !ui.window().is_minimized());
                source.borrow_mut().set_wanted((!visible).then(|| display_wanted(&mapping.borrow())));
                // Light while hidden (also when started with `--tray`), full
                // while visible; only changes reach the sidecar.
                sync_sensor_mode();
                let Ok(reading) = source.borrow_mut().read() else { return };
                *last.borrow_mut() = reading.clone();
                mapping.borrow_mut().max.update(&reading);
                let fi = { let mut f = frame.borrow_mut(); *f = f.wrapping_add(1); *f };
                // The device's own counter (1.2, from `Sent.index`) when it has one.
                // Kept in `frame` too, so a source change redraws the same index.
                let fi = match device_index.load(Ordering::Relaxed) {
                    -1 => fi,
                    i => {
                        *frame.borrow_mut() = i;
                        i
                    }
                };
                // One frame per second to the display, every tick, whether or
                // not the value changed and whether or not the window is
                // visible. The cooler expects this cadence: never skip it.
                device.push(display_fields(&mapping.borrow(), &reading));
                let Some(ui) = ui else { return };
                if ui.get_ui_active() != visible {
                    ui.set_ui_active(visible);
                }
                if !visible {
                    return;
                }
                refresh_options(&ui, &mapping.borrow(), &mut options.borrow_mut(), &reading);
                update_dashboard(&ui, &mapping.borrow(), &reading);
                let sending = ui.get_conn_state() == ConnState::Connected;
                update_display(&ui, &mapping.borrow(), &reading, fi, sending);
            },
        );
    }

    // Whether a tray icon can be shown at all: always on Windows/macOS; on
    // Linux only when the desktop has a StatusNotifier host (stock GNOME does
    // not). When started at logon, wait a few seconds for the panel to come up.
    #[cfg(target_os = "linux")]
    let tray_available = tray::host_available(start_hidden);
    #[cfg(any(windows, target_os = "macos"))]
    let tray_available = true;
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    let tray_available = false;

    // Tray icon: created once the event loop runs (required on macOS). The
    // close button then hides the window instead of quitting; "Close monitor"
    // in the tray menu quits. Without a tray (no StatusNotifier host on Linux,
    // or if creating it fails) closing the window quits as usual and the
    // window is shown even with `--tray`.
    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    let tray_icon: Rc<RefCell<Option<tray_icon::TrayIcon>>> = Rc::new(RefCell::new(None));
    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    if tray_available {
        let (holder, ui_w, show) = (tray_icon.clone(), ui.as_weak(), show.clone());
        Timer::single_shot(Duration::ZERO, move || match tray::create(show) {
            Ok(t) => *holder.borrow_mut() = Some(t),
            Err(e) => {
                eprintln!("tray icon unavailable: {e}");
                if let Some(ui) = ui_w.upgrade() {
                    let _ = ui.show();
                }
            }
        });
    }
    // macOS: a click on the Dock icon shows the hidden window again. Needs the
    // application delegate, which exists once the event loop runs.
    #[cfg(target_os = "macos")]
    {
        let show = show.clone();
        Timer::single_shot(Duration::ZERO, move || {
            if !macos::install_reopen_handler(show) {
                eprintln!("Dock icon reopen hook unavailable; use the menu-bar icon");
            }
        });
    }
    {
        #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
        let has_tray = {
            let t = tray_icon.clone();
            move || t.borrow().is_some()
        };
        #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
        let has_tray = || false;
        ui.window().on_close_requested(move || {
            if !has_tray() {
                let _ = slint::quit_event_loop();
            }
            slint::CloseRequestResponse::HideWindow
        });
    }

    // Started at logon: stay in the tray (only where there is one).
    if !(start_hidden && tray_available) {
        ui.show()?;
    }
    slint::run_event_loop_until_quit()?;
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    instance::release();
    let _ = show; // only used by the tray/instance hooks on some platforms
    #[cfg(windows)]
    drop(launcher);
    Ok(())
}
