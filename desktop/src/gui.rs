//! The Windows interface: a tray icon and a WinUI 3 window.
//!
//! The window is created when opened and dropped when closed; the daemon runs on without it.

mod window;

use crate::config::{self, autostart};
use crate::journal::{self, say};
use crate::{App, clip, proto, win};
use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use std::{fs, thread};
use window::MainWindow;
use windows_reactor as ui;
use windows_reactor::{
    Application, ApplicationContext, ApplicationView, ApplicationViewContext, Callback, Key, LocalSender, Menu,
    MenuItem, NotifyIcon,
};

const WINDOW: &str = "main";

/// Why the phones cannot reach us, if they cannot.
static NET_ERROR: Mutex<Option<String>> = Mutex::new(None);

fn net_error() -> Option<String> {
    NET_ERROR.lock().unwrap().clone()
}

pub fn run(app: Arc<App>, show: bool) -> Result<(), String> {
    std::panic::set_hook(Box::new(|info| {
        say!("Crash: {info}");
        let _ = fs::write(config::dir().join("crash.txt"), info.to_string());
    }));
    app.state.journal.open_history(config::history_dir());
    // The program may have been unpacked elsewhere since autostart was turned on.
    if autostart::is_on()
        && let Err(e) = autostart::set(true)
    {
        say!("Cannot update autostart: {e}");
    }
    start_server(Arc::clone(&app));
    start_clipboard(Arc::clone(&app));

    let icons = Icons::unpack().map_err(|e| format!("cannot write the icons: {e}"))?;
    let state = Arc::clone(&app.state);
    ui::App::run_application::<Shell>(Input { app, icons, show }).map_err(|e| format!("cannot show the window: {e}"))?;
    state.journal.flush();
    std::process::exit(0) // the other threads never end by themselves
}

fn start_server(app: Arc<App>) {
    thread::spawn(move || {
        while let Err(e) = app.server.start() {
            let text = format!("cannot listen on port {}: {e}", proto::HTTP_PORT);
            let mut shown = NET_ERROR.lock().unwrap();
            if shown.as_ref() != Some(&text) {
                say!("{text}");
                *shown = Some(text);
            }
            drop(shown);
            thread::sleep(Duration::from_secs(3));
        }
        *NET_ERROR.lock().unwrap() = None;
        journal::touch();
    });
}

fn start_clipboard(app: Arc<App>) {
    thread::spawn(move || {
        loop {
            match clip::ClipLoop::new(Arc::clone(&app)) {
                Ok(clips) => clips.run(),
                Err(e) => say!("Cannot open the clipboard: {e}"),
            }
            thread::sleep(Duration::from_secs(3));
        }
    });
}

// MARK: - Icons

/// The tray takes icons only from files.
#[derive(Clone)]
struct Icons(PathBuf);

impl Icons {
    fn unpack() -> std::io::Result<Self> {
        let dir = config::dir().join("icons");
        fs::create_dir_all(&dir)?;
        for (name, data) in [
            ("app.ico", &include_bytes!("../assets/clipsync.ico")[..]),
            ("white.ico", include_bytes!("../assets/tray-white.ico")),
            ("white-paused.ico", include_bytes!("../assets/tray-white-paused.ico")),
            ("black.ico", include_bytes!("../assets/tray-black.ico")),
            ("black-paused.ico", include_bytes!("../assets/tray-black-paused.ico")),
        ] {
            fs::write(dir.join(name), data)?;
        }
        Ok(Self(dir))
    }

    fn app(&self) -> PathBuf {
        self.0.join("app.ico")
    }

    fn tray(&self, light: bool, paused: bool) -> PathBuf {
        let color = if light { "black" } else { "white" };
        self.0.join(format!("{color}{}.ico", if paused { "-paused" } else { "" }))
    }
}

// MARK: - Tray

struct Input {
    app: Arc<App>,
    icons: Icons,
    show: bool,
}

#[derive(Clone, Debug)]
enum Message {
    Show,
    Changed,
    Menu(Key),
}

/// What the tray shows; compared on a timer, as it changes from other threads and programs.
#[derive(Clone, PartialEq)]
struct TrayState {
    paused: bool,
    light: bool,
    skip_sensitive: bool,
    online: usize,
    failed: bool,
}

impl TrayState {
    fn read(app: &App) -> Self {
        Self {
            paused: app.state.is_paused(),
            light: win::light_taskbar(),
            skip_sensitive: app.skips_sensitive(),
            online: app.state.journal.devices().iter().filter(|(_, d)| window::is_online(d)).count(),
            failed: net_error().is_some(),
        }
    }
}

struct Watch {
    app: Arc<App>,
    last: TrayState,
    sender: LocalSender<Message>,
}

thread_local! {
    static WATCH: RefCell<Option<Watch>> = const { RefCell::new(None) };
}

unsafe extern "system" fn on_timer(_: *mut std::ffi::c_void, _: u32, _: usize, _: u32) {
    WATCH.with_borrow_mut(|watch| {
        let Some(w) = watch else { return };
        if win::was_started_again() {
            w.app.reload();
            let _ = w.sender.send(Message::Show);
        }
        let now = TrayState::read(&w.app);
        if now != w.last {
            w.last = now;
            let _ = w.sender.send(Message::Changed);
        }
    });
}

struct Shell {
    app: Arc<App>,
    autostart: bool,
}

impl Application for Shell {
    type Input = Input;
    type Message = Message;

    fn create(input: &Input, context: &ApplicationContext<Self>) -> Self {
        let app = Arc::clone(&input.app);
        WATCH.set(Some(Watch {
            last: TrayState::read(&app),
            app: Arc::clone(&app),
            sender: context.sender(),
        }));
        win::every(500, on_timer);
        if input.show {
            context.show_window(WINDOW);
        }
        Self { app, autostart: autostart::is_on() }
    }

    fn update(&mut self, message: Message, context: &ApplicationContext<Self>) {
        match message {
            Message::Show => context.show_window(WINDOW),
            Message::Changed => self.autostart = autostart::is_on(),
            Message::Menu(key) => match key.as_str() {
                Some("open") => context.show_window(WINDOW),
                Some("pause") => self.app.toggle_pause(),
                Some("sensitive") => self.app.toggle_sensitive(),
                Some("autostart") => {
                    self.app.toggle_autostart();
                    self.autostart = autostart::is_on();
                }
                Some("quit") => context.exit(),
                _ => {}
            },
        }
    }

    fn view(&self, input: &Input, context: &ApplicationViewContext<Self>) -> ApplicationView {
        let now = TrayState::read(&self.app);
        let state = if now.failed {
            "ошибка сети".into()
        } else if now.paused {
            "на паузе".into()
        } else if now.online == 0 {
            "никого рядом".into()
        } else {
            format!("на связи: {}", now.online)
        };
        let check = |key: &'static str, label: &str, on: bool| {
            MenuItem::item(key, format!("{}{label}", if on { "✓  " } else { "" }))
        };
        let menu = Menu::new(
            [
                MenuItem::item("open", "Открыть ClipSync"),
                MenuItem::separator("line1"),
                check("pause", "Пауза", now.paused),
                check("sensitive", "Не отправлять пароли", now.skip_sensitive),
                check("autostart", "Запускать при входе в систему", self.autostart),
                MenuItem::separator("line2"),
                MenuItem::item("quit", "Выход"),
            ],
            context.callback(Message::Menu),
        );
        let icon = NotifyIcon::new(input.icons.tray(now.light, now.paused))
            .tooltip(format!("ClipSync: {state}"))
            .on_activate(context.callback(|_| Message::Show))
            .menu(menu);
        ApplicationView::new().notify_icon("tray", icon).window::<MainWindow>(
            WINDOW,
            window::Input {
                app: Arc::clone(&self.app),
                icon: input.icons.app(),
                changed: context.message(Message::Changed),
            },
        )
    }
}

type Changed = Callback<()>;
