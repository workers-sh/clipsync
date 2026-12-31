//! ClipSync desktop daemon: syncs the clipboard with Android phones over the LAN.

mod clip;
mod config;
mod net;
mod proto;
mod state;
mod tray;
mod watch;

use config::{Config, autostart};
use state::SyncState;
use std::env;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

const HELP: &str = "\
Usage: clipsync-desktop [options]

  --token <TOKEN>          use this token and remember it
  --id <NAME>              name of this computer, unique among your computers
  --keep-hours <N>         delete received files after N hours; 0 = never (default 24)
  --skip-sensitive on|off  do not send what password managers mark as secret (default off)
  --autostart on|off       start at login, then exit
  --pair                   show the token as text and QR code, then exit
  --no-tray                run without the tray icon
  --background             run without a console window (Windows)
  --version, --help

Settings are remembered. CLIPSYNC_TOKEN overrides the token for one run.";

/// What the tray and the clipboard loop share.
pub struct App {
    pub state: Arc<SyncState>,
    pub skip_sensitive: AtomicBool,
    config: Mutex<Config>,
}

impl App {
    fn skips_sensitive(&self) -> bool {
        self.skip_sensitive.load(Ordering::Relaxed)
    }

    fn toggle_pause(&self) {
        self.state.paused.fetch_xor(true, Ordering::Relaxed);
    }

    fn toggle_sensitive(&self) {
        let on = !self.skip_sensitive.fetch_xor(true, Ordering::Relaxed);
        let mut config = self.config.lock().unwrap();
        config.skip_sensitive = on;
        if let Err(e) = config.save() {
            eprintln!("[ClipSync] Cannot save settings: {e}");
        }
    }

    fn toggle_autostart(&self) {
        if let Err(e) = autostart::set(!autostart::is_on()) {
            eprintln!("[ClipSync] Cannot change autostart: {e}");
        }
    }
}

fn on_off(value: &str) -> Result<bool, String> {
    match value {
        "on" => Ok(true),
        "off" => Ok(false),
        _ => Err(format!("expected on or off, got '{value}'")),
    }
}

fn print_pairing(token: &str) {
    println!("Token: {token}\n");
    if let Ok(code) = qrcode::QrCode::new(token) {
        let qr = code
            .render::<qrcode::render::unicode::Dense1x2>()
            .dark_color(qrcode::render::unicode::Dense1x2::Light)
            .light_color(qrcode::render::unicode::Dense1x2::Dark)
            .build();
        println!("{qr}\n");
    }
    println!("Scan the code with the phone's camera, copy the text and paste it as the token");
    println!("in the ClipSync page of KernelSU Manager. Anyone with this token can read your clipboard.");
}

fn run() -> Result<(), String> {
    let mut config = Config::load().map_err(|e| format!("cannot read settings: {e}"))?;
    let (mut pair, mut tray, mut background, mut autostart_to) = (false, true, false, None);

    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut value = || args.next().ok_or(format!("{arg} needs a value"));
        match arg.as_str() {
            "--token" => config.token = value()?,
            "--id" => config.id = value()?,
            "--keep-hours" => {
                config.keep_hours = value()?.parse().map_err(|_| "--keep-hours needs a number")?;
            }
            "--skip-sensitive" => config.skip_sensitive = on_off(&value()?)?,
            "--autostart" => autostart_to = Some(on_off(&value()?)?),
            "--pair" => pair = true,
            "--no-tray" => tray = false,
            "--background" => background = true,
            "--version" => {
                println!("clipsync-desktop {}", env!("CARGO_PKG_VERSION"));
                return Ok(());
            }
            "--help" | "-h" => {
                println!("{HELP}");
                return Ok(());
            }
            _ => return Err(format!("unknown option {arg}\n\n{HELP}")),
        }
    }
    let bad_token = |why| format!("bad token: {why}; run with --pair to see the current one");
    if let Some(why) = proto::token_problem(&config.token) {
        return Err(bad_token(why));
    }
    if config.id.is_empty() || config.id.len() > 64 || config.id.chars().any(|c| c.is_control() || c == '=') {
        return Err("--id must be 1 to 64 bytes without '=' or control characters".into());
    }
    config.save().map_err(|e| format!("cannot save settings: {e}"))?;

    if let Some(on) = autostart_to {
        return autostart::set(on).map_err(|e| format!("cannot change autostart: {e}"));
    }
    let mut token = config.token.clone();
    if let Ok(t) = env::var("CLIPSYNC_TOKEN") {
        if let Some(why) = proto::token_problem(&t) {
            return Err(bad_token(why));
        }
        token = t;
    }
    if pair {
        print_pairing(&token);
        return Ok(());
    }
    if background {
        hide_console();
    }

    eprintln!("[ClipSync] {} starting as {}", env!("CARGO_PKG_VERSION"), config.id);
    eprintln!("[ClipSync] Run with --pair to show the token for the phone");
    let state = Arc::new(SyncState::default());
    let server = net::Server::new(proto::Keys::derive(&token), config.id.clone(), Arc::clone(&state));
    server
        .start()
        .map_err(|e| format!("cannot listen on port {}: {e}", proto::HTTP_PORT))?;
    clip::start_cleanup(config.keep_hours);
    let app = Arc::new(App {
        state,
        skip_sensitive: AtomicBool::new(config.skip_sensitive),
        config: Mutex::new(config),
    });
    let clips = clip::ClipLoop::new(Arc::clone(&app)).map_err(|e| format!("cannot open the clipboard: {e}"))?;
    // The clipboard stays on the main thread, as macOS requires.
    if tray { tray::run(app, clips) } else { clips.run() }
}

#[cfg(target_os = "windows")]
fn hide_console() {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn FreeConsole() -> i32;
    }
    unsafe { FreeConsole() };
}

#[cfg(not(target_os = "windows"))]
fn hide_console() {}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("[ClipSync] {e}");
            ExitCode::FAILURE
        }
    }
}
