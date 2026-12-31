//! Tray icon with the few settings worth a click.

use crate::App;
use crate::clip::ClipLoop;
use std::sync::Arc;

#[cfg(target_os = "linux")]
pub fn run(app: Arc<App>, clips: ClipLoop) -> ! {
    use ksni::blocking::TrayMethods;
    use ksni::menu::{CheckmarkItem, StandardItem};

    struct Tray(Arc<App>);

    impl ksni::Tray for Tray {
        fn id(&self) -> String {
            "clipsync".into()
        }
        fn title(&self) -> String {
            "ClipSync".into()
        }
        fn icon_name(&self) -> String {
            "edit-paste".into()
        }
        fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
            let check = |label: &str, checked: bool, toggle: fn(&App)| {
                CheckmarkItem {
                    label: label.into(),
                    checked,
                    activate: Box::new(move |t: &mut Self| toggle(&t.0)),
                    ..Default::default()
                }
                .into()
            };
            vec![
                check("Pause", self.0.state.is_paused(), App::toggle_pause),
                check("Do not send passwords", self.0.skips_sensitive(), App::toggle_sensitive),
                check("Start at login", crate::config::autostart::is_on(), App::toggle_autostart),
                ksni::MenuItem::Separator,
                StandardItem {
                    label: "Quit".into(),
                    activate: Box::new(|_| std::process::exit(0)),
                    ..Default::default()
                }
                .into(),
            ]
        }
    }

    // Plenty of Linux desktops have no tray; sync works without it.
    // At login we may start before the panel, so the icon waits for one to appear.
    let _handle = Tray(app)
        .assume_sni_available(true)
        .spawn()
        .map_err(|e| eprintln!("[ClipSync] No tray icon: {e}"));
    clips.run()
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
pub fn run(app: Arc<App>, clips: ClipLoop) -> ! {
    use crate::clip::TICK;
    use std::time::Instant;
    use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem};
    use tray_icon::{Icon, TrayIcon, TrayIconBuilder};
    use winit::application::ApplicationHandler;
    use winit::event::{StartCause, WindowEvent};
    use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
    use winit::window::WindowId;

    struct Items {
        _icon: TrayIcon,
        pause: CheckMenuItem,
        sensitive: CheckMenuItem,
        autostart: CheckMenuItem,
        quit: MenuItem,
    }

    struct Handler {
        app: Arc<App>,
        clips: ClipLoop,
        items: Option<Items>,
    }

    fn build(app: &App) -> Result<Items, Box<dyn std::error::Error>> {
        let pause = CheckMenuItem::new("Pause", true, app.state.is_paused(), None);
        let sensitive = CheckMenuItem::new("Do not send passwords", true, app.skips_sensitive(), None);
        let autostart = CheckMenuItem::new("Start at login", true, crate::config::autostart::is_on(), None);
        let quit = MenuItem::new("Quit", true, None);
        let menu = Menu::with_items(&[&pause, &sensitive, &autostart, &PredefinedMenuItem::separator(), &quit])?;
        let png = image::load_from_memory(include_bytes!("../../docs/assets/icon.png"))?;
        let rgba = png.thumbnail(64, 64).to_rgba8();
        let (w, h) = rgba.dimensions();
        let icon = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_tooltip("ClipSync")
            .with_icon(Icon::from_rgba(rgba.into_raw(), w, h)?)
            .build()?;
        Ok(Items { _icon: icon, pause, sensitive, autostart, quit })
    }

    impl ApplicationHandler for Handler {
        fn new_events(&mut self, _: &ActiveEventLoop, cause: StartCause) {
            // macOS wants the icon created once the event loop is running.
            if cause == StartCause::Init {
                self.items = build(&self.app)
                    .map_err(|e| eprintln!("[ClipSync] No tray icon: {e}"))
                    .ok();
            }
        }
        fn resumed(&mut self, _: &ActiveEventLoop) {}
        fn window_event(&mut self, _: &ActiveEventLoop, _: WindowId, _: WindowEvent) {}
        fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
            while let (Ok(ev), Some(items)) = (MenuEvent::receiver().try_recv(), &self.items) {
                if ev.id == items.quit.id() {
                    std::process::exit(0);
                } else if ev.id == items.pause.id() {
                    self.app.toggle_pause();
                } else if ev.id == items.sensitive.id() {
                    self.app.toggle_sensitive();
                } else if ev.id == items.autostart.id() {
                    self.app.toggle_autostart();
                }
                items.pause.set_checked(self.app.state.is_paused());
                items.sensitive.set_checked(self.app.skips_sensitive());
                items.autostart.set_checked(crate::config::autostart::is_on());
            }
            self.clips.tick();
            event_loop.set_control_flow(ControlFlow::WaitUntil(Instant::now() + TICK));
        }
    }

    let mut builder = EventLoop::builder();
    #[cfg(target_os = "macos")]
    {
        use winit::platform::macos::{ActivationPolicy, EventLoopBuilderExtMacOS};
        builder.with_activation_policy(ActivationPolicy::Accessory); // no Dock icon
    }
    let event_loop = match builder.build() {
        Ok(l) => l,
        Err(e) => {
            eprintln!("[ClipSync] No tray icon: {e}");
            clips.run()
        }
    };
    let mut handler = Handler { app, clips, items: None };
    let result = event_loop.run_app(&mut handler);
    eprintln!("[ClipSync] Event loop ended: {result:?}");
    std::process::exit(1)
}
