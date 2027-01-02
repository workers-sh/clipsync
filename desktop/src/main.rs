//! ClipSync desktop daemon: syncs the clipboard with Android phones and other computers over the LAN.
#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

mod clip;
mod config;
#[cfg(target_os = "windows")]
mod gui;
mod history;
mod journal;
mod net;
mod peer;
mod proto;
mod state;
#[cfg(not(target_os = "windows"))]
mod tray;
mod watch;
#[cfg(target_os = "windows")]
mod win;

use config::{Config, autostart};
use journal::say;
use net::{Identity, Server};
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
  --no-tray                run without the tray icon and the window
  --background             start in the tray, without opening the window (Windows)
  --version, --help

Settings are remembered. CLIPSYNC_TOKEN overrides the token for one run.";

/// What the tray, the window and the clipboard loop share.
pub struct App {
    pub state: Arc<SyncState>,
    pub server: Arc<Server>,
    /// Clips from the history to put back into the clipboard.
    pub picked: Mutex<Vec<Arc<state::Clip>>>,
    /// Send the clipboard even if it has not changed.
    pub send_now: AtomicBool,
    pub skip_sensitive: AtomicBool,
    config: Mutex<Config>,
}

impl App {
    fn new(config: Config, token: &str) -> Arc<Self> {
        let state = Arc::new(SyncState::default());
        Arc::new(Self {
            server: Server::new(Identity::new(token, &config.id), Arc::clone(&state)),
            state,
            picked: Mutex::default(),
            send_now: AtomicBool::new(false),
            skip_sensitive: AtomicBool::new(config.skip_sensitive),
            config: Mutex::new(config),
        })
    }

    pub fn config(&self) -> Config {
        self.config.lock().unwrap().clone()
    }

    /// Saves the changed settings and puts them into effect.
    pub fn configure(&self, change: impl FnOnce(&mut Config)) -> std::io::Result<()> {
        let mut config = self.config.lock().unwrap();
        let mut new = config.clone();
        change(&mut new);
        if let Err(e) = new.save() {
            say!("Cannot save settings: {e}");
            return Err(e);
        }
        self.adopt(&mut config, new);
        Ok(())
    }

    /// Picks up what another start of the program saved, such as `--token`.
    #[cfg(target_os = "windows")]
    pub fn reload(&self) {
        let mut config = self.config.lock().unwrap();
        match Config::load() {
            Ok(new) if new != *config => self.adopt(&mut config, new),
            Ok(_) => {}
            Err(e) => say!("Cannot read settings: {e}"),
        }
    }

    fn adopt(&self, config: &mut Config, new: Config) {
        let me = self.server.identity();
        // CLIPSYNC_TOKEN may have put another token into use; keep it until the saved one changes.
        let token = if new.token == config.token { &me.token } else { &new.token };
        if *token != me.token || new.id != me.id {
            self.server.set_identity(Identity::new(token, &new.id));
        }
        self.skip_sensitive.store(new.skip_sensitive, Ordering::Relaxed);
        *config = new;
        journal::touch();
    }

    fn skips_sensitive(&self) -> bool {
        self.skip_sensitive.load(Ordering::Relaxed)
    }

    fn toggle_pause(&self) {
        self.state.paused.fetch_xor(true, Ordering::Relaxed);
        journal::touch();
    }

    fn toggle_sensitive(&self) {
        let _ = self.configure(|c| c.skip_sensitive = !c.skip_sensitive); // already logged
    }

    fn toggle_autostart(&self) {
        if let Err(e) = autostart::set(!autostart::is_on()) {
            say!("Cannot change autostart: {e}");
        }
        journal::touch();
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
    println!("On the phone, tap the ClipSync tile in the quick settings, then add a computer.");
    println!("On another computer, run clipsync-desktop --token with this token.");
    println!("Anyone with this token can read your clipboard.");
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
    if !config::id_is_ok(&config.id) {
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

    #[cfg(target_os = "windows")]
    {
        if tray && !win::claim_single_instance(!background) {
            return Ok(()); // the one already running shows its window
        }
        if tray || background {
            win::leave_console();
        }
    }
    #[cfg(not(target_os = "windows"))]
    let _ = background; // there is no console window to hide

    say!("{} starting as {}", env!("CARGO_PKG_VERSION"), config.id);
    say!("Run with --pair to show the token for the phone");
    let app = App::new(config, &token);
    clip::start_cleanup(Arc::clone(&app));

    #[cfg(target_os = "windows")]
    if tray {
        return gui::run(app, !background);
    }

    app.server
        .start()
        .map_err(|e| format!("cannot listen on port {}: {e}", proto::HTTP_PORT))?;
    let clips = clip::ClipLoop::new(Arc::clone(&app)).map_err(|e| format!("cannot open the clipboard: {e}"))?;
    // The clipboard stays on the main thread, as macOS requires.
    #[cfg(not(target_os = "windows"))]
    if tray {
        tray::run(app, clips)
    }
    clips.run()
}

fn main() -> ExitCode {
    #[cfg(target_os = "windows")]
    win::join_console();
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            say!("{e}");
            #[cfg(target_os = "windows")]
            win::alert(&e);
            ExitCode::FAILURE
        }
    }
}
