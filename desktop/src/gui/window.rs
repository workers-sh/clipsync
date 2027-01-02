//! The window: overview, history, pairing, settings and log.

use super::{Changed, net_error};
use crate::config::{autostart, id_is_ok};
use crate::journal::{self, Device, Entry, say};
use crate::state::Clip;
use crate::{App, clip, proto, win};
use image::ImageEncoder;
use std::collections::HashMap;
use std::net::{IpAddr, UdpSocket};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, SystemTime};
use windows_reactor::*;

const REFRESH: Duration = Duration::from_millis(500);
/// A device asks for clips at least every 25 s while it is awake.
const ONLINE: Duration = Duration::from_secs(40);
/// History rows to show at first and to add at a time.
const HISTORY_STEP: usize = 50;
const SHOWN_LINES: usize = 200;
const UNREADABLE: &str = "Не удалось прочитать запись: её файл удалён или занят.";
const PROJECT: &str = "https://github.com/workers-sh/clipsync";

pub fn is_online(device: &Device) -> bool {
    device.last_seen.elapsed().is_ok_and(|t| t < ONLINE)
}

#[derive(Clone)]
pub struct Input {
    pub app: Arc<App>,
    pub icon: PathBuf,
    /// Tells the tray to look again.
    pub changed: Changed,
}

impl PartialEq for Input {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.app, &other.app) && self.icon == other.icon && self.changed == other.changed
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Page {
    Overview,
    History,
    Pairing,
    Settings,
    Log,
}

const PAGES: [(Page, &str, &str, Symbol); 5] = [
    (Page::Overview, "overview", "Обзор", Symbol::Home),
    (Page::History, "history", "История", Symbol::Clock),
    (Page::Pairing, "pairing", "Подключение", Symbol::CellPhone),
    (Page::Settings, "settings", "Настройки", Symbol::Setting),
    (Page::Log, "log", "Журнал", Symbol::Document),
];

/// Asks before doing what cannot be undone.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Question {
    NewToken,
    DeleteFiles,
    ClearHistory,
}

#[derive(Clone)]
pub enum Message {
    Tick,
    Go(Option<String>),
    Open(&'static str),
    Pause(bool),
    Sensitive(bool),
    Autostart(bool),
    KeepHours(Option<f64>),
    IdTyped(String),
    IdSave,
    TokenTyped(String),
    TokenSave,
    TokenShow,
    TokenCopy,
    Ask(&'static str),
    Answered(bool),
    SendClipboard,
    Dropped(Vec<PathBuf>),
    Sent(Result<String, String>),
    Copy(u64),
    /// A clip read from the history, and whether to send it or to put it into the clipboard.
    Loaded(Option<Arc<Clip>>, bool),
    Resend(u64),
    ShowFile(u64),
    Thumbnail(u64, Option<Vec<u8>>),
    Forget(u64),
    MoreHistory,
    OpenFolder,
    CopyLog,
    ClearLog,
    OpenProject,
    CloseNotice,
}

pub struct MainWindow {
    app: Arc<App>,
    page: Page,
    revision: u64,
    ticks: u32,
    _timer: ComponentTimer,
    autostart: bool,
    address: Option<IpAddr>,
    id: String,
    token: String,
    token_shown: bool,
    qr: (String, EncodedImage),
    question: Option<Question>,
    notice: Option<(InfoBarSeverity, String)>,
    /// In ticks.
    notice_age: u32,
    /// `None` while being made, or if the image cannot be read.
    thumbnails: HashMap<u64, Option<EncodedImage>>,
    history_shown: usize,
}

impl Component for MainWindow {
    type Input = Input;
    type Message = Message;

    fn create(input: &Input, context: &ComponentContext<Self>) -> Self {
        let app = Arc::clone(&input.app);
        let token = app.server.identity().token.clone();
        // Nobody to sync with yet: start with how to connect.
        let page = if app.state.journal.devices().is_empty() { Page::Pairing } else { Page::Overview };
        Self {
            page,
            revision: journal::revision(),
            ticks: 0,
            _timer: context.set_timeout(REFRESH, Message::Tick),
            autostart: autostart::is_on(),
            address: local_address(),
            id: app.config().id,
            qr: (token.clone(), qr_png(&token)),
            token: String::new(),
            token_shown: false,
            question: None,
            notice: None,
            notice_age: 0,
            thumbnails: HashMap::new(),
            history_shown: HISTORY_STEP,
            app,
        }
    }

    fn update(&mut self, message: Message, context: &ComponentContext<Self>) {
        let journal = &self.app.state.journal;
        if !matches!(message, Message::Tick) {
            self.notice_age = 0;
        }
        match message {
            Message::Tick => self.tick(context),
            Message::Go(tag) => {
                if let Some(page) = PAGES.iter().find(|p| Some(p.1) == tag.as_deref()) {
                    if self.page != page.0 {
                        self.notice = None;
                        self.history_shown = HISTORY_STEP;
                    }
                    self.page = page.0;
                    self.make_thumbnails(context);
                }
            }
            Message::Open(tag) => self.update(Message::Go(Some(tag.into())), context),
            Message::Pause(on) => {
                if on != self.app.state.is_paused() {
                    self.app.toggle_pause();
                    context.input().changed.call(());
                }
            }
            Message::Sensitive(on) => {
                let saved = self.app.configure(|c| c.skip_sensitive = on);
                self.report(saved, None);
                context.input().changed.call(());
            }
            Message::Autostart(on) => {
                let done = autostart::set(on);
                self.autostart = autostart::is_on();
                self.report(done, None);
                context.input().changed.call(());
            }
            Message::KeepHours(hours) => {
                let hours = hours.unwrap_or(0.0).clamp(0.0, 87_600.0).round() as u64;
                if hours != self.app.config().keep_hours {
                    let saved = self.app.configure(|c| c.keep_hours = hours);
                    self.report(saved, None);
                }
            }
            Message::IdTyped(id) => self.id = id,
            Message::IdSave => {
                let id = self.id.trim().to_string();
                if id_is_ok(&id) {
                    let saved = self.app.configure(|c| c.id.clone_from(&id));
                    self.report(saved, Some("Имя изменено. Телефон найдёт компьютер заново за несколько секунд."));
                    self.id = id;
                } else {
                    self.fail("Имя не должно быть пустым, длинным или содержать знак «=».");
                }
            }
            Message::TokenTyped(token) => self.token = token,
            Message::TokenSave => {
                let token = self.token.trim().to_string();
                if proto::token_problem(&token).is_some() {
                    self.fail("Токен не подходит: нужно от 16 символов, только латинские буквы, цифры и знаки . _ -");
                } else {
                    self.set_token(token, "Токен сохранён. Устройства с этим же токеном подключатся сами.");
                }
            }
            Message::TokenShow => self.token_shown = !self.token_shown,
            Message::TokenCopy => {
                self.put_text(&self.app.server.identity().token.clone());
                self.notice = Some((InfoBarSeverity::Success, "Токен скопирован.".into()));
            }
            Message::Ask(what) => {
                self.question = Some(match what {
                    "token" => Question::NewToken,
                    "history" => Question::ClearHistory,
                    _ => Question::DeleteFiles,
                });
            }
            Message::Answered(yes) => match self.question.take() {
                Some(Question::NewToken) if yes => {
                    let token = proto::hex(&proto::random::<16>());
                    self.set_token(token, "Новый токен готов. Подключите устройства заново.");
                }
                Some(Question::DeleteFiles) if yes => {
                    let n = clip::remove_older(&clip::downloads_dir(), Duration::ZERO);
                    self.notice = Some((InfoBarSeverity::Success, format!("Удалено файлов: {n}.")));
                }
                Some(Question::ClearHistory) if yes => {
                    journal.clear_entries();
                    self.thumbnails.clear();
                }
                _ => {}
            },
            Message::SendClipboard => {
                self.app.send_now.store(true, Ordering::Relaxed);
                self.page = Page::History;
            }
            Message::Dropped(paths) => match <[PathBuf; 1]>::try_from(paths) {
                Ok([path]) => {
                    let app = Arc::clone(&self.app);
                    context.spawn_background(move |_| {
                        Message::Sent(clip::prepare_file(path).map(|c| {
                            let name = c.name.clone();
                            app.state.publish(Arc::new(c));
                            name
                        }))
                    });
                }
                Err(_) => self.fail("Можно отправить только один файл за раз."),
            },
            Message::Sent(Ok(name)) => {
                self.notice = Some((InfoBarSeverity::Success, format!("Файл {name} готов к отправке.")));
            }
            Message::Sent(Err(why)) => {
                say!("Not sent: {why}");
                self.fail("Не отправлено: это папка, пустой файл или файл больше 25 МБ.");
            }
            Message::Copy(id) => self.load(id, false, context),
            Message::Resend(id) => self.load(id, true, context),
            Message::Loaded(None, _) => self.fail(UNREADABLE),
            Message::Loaded(Some(clip), true) => self.app.state.publish(clip),
            Message::Loaded(Some(clip), false) => {
                self.app.picked.lock().unwrap().push(clip);
                self.notice = Some((InfoBarSeverity::Success, "Скопировано в буфер обмена.".into()));
            }
            Message::ShowFile(id) => {
                if let Some(path) = journal.entry(id).and_then(|e| e.path) {
                    win::show_in_folder(&path);
                }
            }
            Message::Thumbnail(id, png) => {
                self.thumbnails.insert(id, png.map(EncodedImage::new));
            }
            Message::Forget(id) => journal.delete_entry(id),
            Message::MoreHistory => {
                self.history_shown += HISTORY_STEP;
                self.make_thumbnails(context);
            }
            Message::OpenFolder => {
                let dir = clip::downloads_dir();
                let _ = std::fs::create_dir_all(&dir);
                win::open(&dir.to_string_lossy());
            }
            Message::CopyLog => {
                let lines = journal::lines(usize::MAX);
                let text: Vec<_> = lines.iter().rev().map(|(at, s)| format!("{} {s}\r\n", clock(*at, true))).collect();
                self.put_text(&text.concat());
                self.notice = Some((InfoBarSeverity::Success, "Журнал скопирован.".into()));
            }
            Message::ClearLog => journal::clear_lines(),
            Message::OpenProject => win::open(PROJECT),
            Message::CloseNotice => self.notice = None,
        }
    }

    fn view(&self, input: &Input, context: &mut ViewContext<Self>) -> View {
        context.window_visuals(
            WindowVisuals::new()
                .backdrop(SystemBackdrop::Mica)
                .client_size(1060.0, 720.0)
                .constraints(WindowConstraints {
                    min_width: Some(640.0),
                    min_height: Some(480.0),
                    ..Default::default()
                })
                .icon(input.icon.to_string_lossy().into_owned()),
        );
        let title = PAGES.iter().find(|p| p.0 == self.page).map_or("", |p| p.2);
        let body = match self.page {
            Page::Overview => self.overview(context),
            Page::History => self.history(context),
            Page::Pairing => self.pairing(context),
            Page::Settings => self.settings(context),
            Page::Log => self.log(context),
        };
        let notice: View = match &self.notice {
            Some((severity, text)) => InfoBar::new()
                .severity(*severity)
                .message(text)
                .is_open(true)
                .on_closed(context.message(Message::CloseNotice))
                .automation_id("notice")
                .into(),
            None => StackPanel::new().into(),
        };
        // The key makes every page start at its top.
        let page = ScrollViewer::new().content(
            StackPanel::new()
                .spacing(12.0)
                .max_width(900.0)
                .margin(Thickness::new(28.0, 12.0, 28.0, 28.0))
                .children((
                    TextBlock::new()
                        .text(title)
                        .font_size(28.0)
                        .font_weight(FontWeight::SEMI_BOLD)
                        .automation_heading_level(AutomationHeadingLevel::Level1),
                    notice,
                    body,
                )),
        );
        let items = PAGES.map(|(page, tag, label, icon)| {
            NavigationViewItem::new()
                .tag(tag)
                .icon(icon)
                .content(label)
                .is_selected(self.page == page)
                .automation_id(format!("nav-{tag}"))
                .into()
        });
        let nav = NavigationView::new()
            .is_settings_visible(false)
            .is_back_button_visible(NavigationViewBackButtonVisible::Collapsed)
            .open_pane_length(220.0)
            .menu_items(items)
            .on_selected_tag_changed(context.callback(|tag: Option<Rc<str>>| Message::Go(tag.map(|t| t.to_string()))))
            .content(Grid::new().keyed_children([keyed(title, page)]));
        let content = nav.content_dialog(self.dialog(context));
        context.window_frame("ClipSync", content)
    }
}

// MARK: - State

impl MainWindow {
    fn tick(&mut self, context: &ComponentContext<Self>) {
        self._timer = context.set_timeout(REFRESH, Message::Tick);
        self.ticks += 1;
        if self.ticks.is_multiple_of(20) {
            self.address = local_address();
        }
        // Good news need not be closed by hand.
        match &self.notice {
            Some((InfoBarSeverity::Success, _)) if self.notice_age >= 10 => self.notice = None,
            Some(_) => self.notice_age += 1,
            None => self.notice_age = 0,
        }
        let revision = journal::revision();
        if revision == self.revision {
            return;
        }
        self.revision = revision;
        let token = self.app.server.identity().token.clone();
        if token != self.qr.0 {
            self.qr = (token.clone(), qr_png(&token));
        }
        self.make_thumbnails(context);
    }

    fn make_thumbnails(&mut self, context: &ComponentContext<Self>) {
        if self.page != Page::History {
            return;
        }
        let (entries, _) = self.app.state.journal.entries(self.history_shown);
        self.thumbnails.retain(|id, _| entries.iter().any(|e| e.id == *id));
        for e in entries {
            if e.kind == "image" && e.secret.is_none() && !self.thumbnails.contains_key(&e.id) {
                self.thumbnails.insert(e.id, None);
                let app = Arc::clone(&self.app);
                context.spawn_background(move |_| {
                    Message::Thumbnail(e.id, app.state.journal.clip(e.id).and_then(|c| thumbnail(&c.data)))
                });
            }
        }
    }

    fn load(&self, id: u64, send: bool, context: &ComponentContext<Self>) {
        let app = Arc::clone(&self.app);
        context.spawn_background(move |_| Message::Loaded(app.state.journal.clip(id), send));
    }

    fn fail(&mut self, text: &str) {
        self.notice = Some((InfoBarSeverity::Error, text.into()));
    }

    fn report(&mut self, result: std::io::Result<()>, success: Option<&str>) {
        match (result, success) {
            (Err(e), _) => self.fail(&format!("Не удалось сохранить: {e}")),
            (Ok(()), Some(text)) => self.notice = Some((InfoBarSeverity::Success, text.into())),
            (Ok(()), None) => {}
        }
    }

    fn set_token(&mut self, token: String, success: &str) {
        let saved = self.app.configure(|c| c.token.clone_from(&token));
        if saved.is_ok() {
            self.qr = (token.clone(), qr_png(&token));
            self.token.clear();
        }
        self.report(saved, Some(success));
    }

    /// Puts text into the clipboard without sending it anywhere.
    fn put_text(&self, text: &str) {
        self.app.picked.lock().unwrap().push(Arc::new(Clip {
            kind: "text".into(),
            mime: "text/plain".into(),
            name: "clip.txt".into(),
            hash: proto::sha256_hex(text.as_bytes()),
            data: text.into(),
            secret: false,
        }));
    }
}

// MARK: - Pages

type Context<'a> = &'a ViewContext<MainWindow>;

impl MainWindow {
    fn overview(&self, context: Context) -> View {
        let state = &self.app.state;
        let paused = state.is_paused();
        let error = net_error();
        let devices = state.journal.devices();
        let online = devices.iter().filter(|(_, d)| is_online(d)).count();
        let (title, color) = if error.is_some() {
            ("Нет связи", RED)
        } else if paused {
            ("На паузе", YELLOW)
        } else if online > 0 {
            ("Работает", GREEN)
        } else {
            ("Ждёт устройства", YELLOW)
        };
        let address = self.address.map_or("нет сети".into(), |a| a.to_string());
        let button = Button::new()
            .content(if paused { "Продолжить" } else { "Пауза" })
            .style(if paused { ButtonStyle::Accent } else { ButtonStyle::Default })
            .on_click(context.message(Message::Pause(!paused)))
            .automation_id("pause");
        let status = card(row(
            dot(color),
            title,
            &format!("{} · {address}", self.app.server.identity().id),
            button,
        ));

        let problem: View = match &error {
            Some(_) => InfoBar::new()
                .severity(InfoBarSeverity::Error)
                .is_open(true)
                .is_closable(false)
                .title("Порт 45891 занят")
                .message("Похоже, запущена ещё одна копия ClipSync или другая программа. Закройте её: связь восстановится сама.")
                .into(),
            None => StackPanel::new().into(),
        };

        let totals = state.journal.totals();
        let stats = Grid::new()
            .columns([GridLength::STAR, GridLength::STAR])
            .column_spacing(12.0)
            .children((
                stat("Отправлено", totals.sent, totals.sent_bytes),
                stat("Получено", totals.received, totals.received_bytes).grid_column(1),
            ));

        let list: View = if devices.is_empty() {
            card(row(
                icon(Symbol::CellPhone),
                "Устройств пока нет",
                "Подключите телефон или второй компьютер",
                Button::new()
                    .content("Подключить")
                    .style(ButtonStyle::Accent)
                    .on_click(context.message(Message::Open("pairing"))),
            ))
            .into()
        } else {
            StackPanel::new()
                .spacing(4.0)
                .keyed_children(devices.iter().map(|(ip, d)| keyed(ip.to_string(), device_card(*ip, d))))
                .into()
        };

        let drop = Border::new()
            .background(ThemeBrush::CardBackground)
            .border_brush(ThemeBrush::CardStroke)
            .border_thickness(1.0)
            .corner_radius(8.0)
            .padding(Thickness::uniform(20.0))
            .drop_policy(
                DragDropPolicy::new()
                    .storage_items(DragDropAction::new(DragDropOperation::Copy).caption("Отправить")),
            )
            .on_drop(context.callback(|data| {
                Message::Dropped(match data {
                    DroppedData::StorageItems(items) => items.into_iter().map(|i| i.path.into()).collect(),
                    _ => Vec::new(),
                })
            }))
            .content(row(
                icon(Symbol::Upload),
                "Отправить файл",
                "Перетащите его сюда, до 25 МБ",
                Button::new()
                    .content("Отправить буфер обмена")
                    .is_enabled(!paused)
                    .on_click(context.message(Message::SendClipboard))
                    .automation_id("send-clipboard"),
            ));

        stack((status, problem, stats, heading("Устройства"), list, heading("Отправка"), drop))
    }

    fn history(&self, context: Context) -> View {
        let (entries, total) = self.app.state.journal.entries(self.history_shown);
        if entries.is_empty() {
            return card(row(
                icon(Symbol::Clock),
                "Пока пусто",
                "Скопируйте что-нибудь здесь или на телефоне",
                StackPanel::new(),
            ))
            .into();
        }
        let head = Grid::new().columns([GridLength::STAR, GridLength::Auto]).children((
            note(&format!("Записей: {total}. Хранятся на этом компьютере без срока, пароли на диск не пишутся.")).vertical_alignment(VerticalAlignment::Center),
            Button::new()
                .content("Очистить")
                .grid_column(1)
                .on_click(context.message(Message::Ask("history")))
                .automation_id("clear-history"),
        ));
        let paused = self.app.state.is_paused();
        let rows: Vec<_> = entries
            .iter()
            .map(|e| keyed(e.id, self.entry(e, paused, context)))
            .collect();
        let more: View = if total > entries.len() {
            Button::new()
                .content("Показать ещё")
                .horizontal_alignment(HorizontalAlignment::Center)
                .on_click(context.message(Message::MoreHistory))
                .automation_id("more-history")
                .into()
        } else {
            StackPanel::new().into()
        };
        stack((head, StackPanel::new().spacing(4.0).keyed_children(rows), more))
    }

    fn entry(&self, e: &Entry, paused: bool, context: Context) -> View {
        let picture: View = match self.thumbnails.get(&e.id) {
            Some(Some(png)) => Border::new()
                .corner_radius(4.0)
                .width(48.0)
                .height(36.0)
                .content(Image::new().source_data(png.clone()).stretch(Stretch::Uniform))
                .into(),
            _ => icon(match e.kind.as_str() {
                "text" => Symbol::Font,
                "image" => Symbol::Pictures,
                _ => Symbol::Document,
            })
            .into(),
        };
        let title = if e.secret.is_some() {
            "Скрыто: это пароль".into()
        } else if e.kind == "text" {
            e.preview.clone()
        } else {
            e.name.clone()
        };
        let way = match &e.from {
            Some(name) => format!("↓ {name}"),
            None if e.delivered == 0 => "↑ ещё не доставлено".into(),
            None => format!("↑ доставлено: {}", e.delivered),
        };
        let sub = format!("{way} · {} · {}", clock(e.at, false), bytes(e.size));
        let small = |symbol, tip: &str, message| {
            Button::new()
                .content(SymbolIcon::new().symbol(symbol))
                .style(ButtonStyle::Subtle)
                .automation_name(tip)
                .on_click(context.message(message))
        };
        let mut buttons: Vec<View> = Vec::new();
        if e.path.as_ref().is_some_and(|p| p.exists()) {
            buttons.push(small(Symbol::Folder, "Показать в папке", Message::ShowFile(e.id)).tooltip("Показать в папке"));
        }
        // Copying a file we sent would only make a second copy of it.
        if e.kind != "file" || e.from.is_some() {
            buttons.push(small(Symbol::Copy, "Копировать", Message::Copy(e.id)).tooltip("Копировать"));
        }
        if !paused {
            buttons.push(small(Symbol::Send, "Отправить на устройства", Message::Resend(e.id)).tooltip("Отправить на устройства"));
        }
        buttons.push(small(Symbol::Delete, "Удалить из истории", Message::Forget(e.id)).tooltip("Удалить из истории"));
        let buttons = StackPanel::new().orientation(Orientation::Horizontal).children(buttons);
        card(row(picture, &title, &sub, buttons)).into()
    }

    fn pairing(&self, context: Context) -> View {
        let token = &self.qr.0;
        let shown = if self.token_shown { token.clone() } else { "•".repeat(token.len().min(32)) };
        let qr = Border::new()
            .background(Color::rgb(255, 255, 255))
            .corner_radius(8.0)
            .padding(Thickness::uniform(8.0))
            .vertical_alignment(VerticalAlignment::Top)
            .content(
                Image::new()
                    .source_data(self.qr.1.clone())
                    .width(200.0)
                    .height(200.0)
                    .automation_name("QR-код с токеном")
                    .automation_id("qr"),
            );
        let step = |n: u8, text: &str| TextBlock::new().text(format!("{n}. {text}")).text_wrapping(TextWrapping::Wrap);
        let steps = StackPanel::new().spacing(8.0).grid_column(1).children((
            strong("Телефон"),
            step(1, "Подключите телефон к той же сети Wi-Fi."),
            step(2, "Откройте шторку и нажмите плитку ClipSync."),
            step(3, "Нажмите «Подключить компьютер» и наведите камеру на код."),
            strong("Второй компьютер").margin(Thickness::new(0.0, 8.0, 0.0, 0.0)),
            TextBlock::new()
                .text("Скопируйте токен и вставьте его в ClipSync на другом компьютере. Дальше они найдут друг друга сами, телефон для этого не нужен.")
                .text_wrapping(TextWrapping::Wrap),
        ));
        let code = card(
            Grid::new()
                .columns([GridLength::Auto, GridLength::STAR])
                .column_spacing(24.0)
                .children((qr, steps)),
        );
        let current = card(StackPanel::new().spacing(10.0).children((
            strong("Токен этого компьютера"),
            TextBlock::new()
                .text(shown)
                .font_family("Consolas")
                .text_wrapping(TextWrapping::Wrap)
                .is_text_selection_enabled(self.token_shown)
                .automation_id("token"),
            StackPanel::new().orientation(Orientation::Horizontal).spacing(8.0).children((
                Button::new()
                    .content(if self.token_shown { "Скрыть" } else { "Показать" })
                    .on_click(context.message(Message::TokenShow))
                    .automation_id("token-show"),
                Button::new()
                    .content("Копировать")
                    .on_click(context.message(Message::TokenCopy))
                    .automation_id("token-copy"),
                Button::new()
                    .content("Создать новый")
                    .on_click(context.message(Message::Ask("token")))
                    .automation_id("token-new"),
            )),
            note("Любой, у кого есть этот токен, может читать ваш буфер обмена в этой сети."),
        )));
        let other = card(StackPanel::new().spacing(10.0).children((
            strong("Токен с другого устройства"),
            Grid::new()
                .columns([GridLength::STAR, GridLength::Auto])
                .column_spacing(8.0)
                .children((
                    TextBox::new()
                        .placeholder_text("Вставьте токен")
                        .text(&self.token)
                        .on_text_changed(context.callback(|t: Rc<str>| Message::TokenTyped(t.to_string())))
                        .automation_name("Токен с другого устройства")
                        .automation_id("token-input"),
                    Button::new()
                        .content("Сохранить")
                        .style(ButtonStyle::Accent)
                        .grid_column(1)
                        .is_enabled(!self.token.trim().is_empty())
                        .on_click(context.message(Message::TokenSave))
                        .automation_id("token-save"),
                )),
        )));
        let hint = note("Устройства не видят друг друга? Разрешите ClipSync в брандмауэре Windows для частных сетей и проверьте, что в роутере выключена изоляция клиентов.");
        stack((code, current, other, hint))
    }

    fn settings(&self, context: Context) -> View {
        let config = self.app.config();
        let toggle = |on: bool, name: &str, id: &str, message: fn(bool) -> Message| {
            ToggleSwitch::new()
                .is_on(on)
                .on_content("Вкл.")
                .off_content("Выкл.")
                .min_width(0.0)
                .automation_name(name)
                .automation_id(id)
                .on_toggled(context.callback(message))
        };
        let sensitive = card(row(
            icon(Symbol::ProtectedDocument),
            "Не отправлять пароли",
            "Пропускать то, что менеджер паролей пометил как секретное",
            toggle(config.skip_sensitive, "Не отправлять пароли", "sensitive", Message::Sensitive),
        ));
        let autostart = card(row(
            icon(Symbol::Play),
            "Запускать при входе в систему",
            "ClipSync стартует в трее, без окна",
            toggle(self.autostart, "Запускать при входе в систему", "autostart", Message::Autostart),
        ));
        let changed = self.id.trim() != config.id;
        let name = card(row(
            icon(Symbol::Rename),
            "Имя компьютера",
            "Под ним компьютер видят остальные; у каждого своё",
            StackPanel::new().orientation(Orientation::Horizontal).spacing(8.0).children((
                TextBox::new()
                    .text(&self.id)
                    .width(220.0)
                    .on_text_changed(context.callback(|t: Rc<str>| Message::IdTyped(t.to_string())))
                    .automation_name("Имя компьютера")
                    .automation_id("id-input"),
                Button::new()
                    .content("Сохранить")
                    .is_enabled(changed)
                    .on_click(context.message(Message::IdSave))
                    .automation_id("id-save"),
            )),
        ));
        let keep = card(row(
            icon(Symbol::Clock),
            "Хранить полученные файлы, часов",
            "Потом они удаляются; 0 — не удалять никогда",
            NumberBox::new()
                .minimum(0.0)
                .maximum(87_600.0)
                .small_change(1.0)
                .value(config.keep_hours as f64)
                .spin_button_placement_mode(NumberBoxSpinButtonPlacementMode::Inline)
                .width(150.0)
                .on_value_changed(context.callback(Message::KeepHours))
                .automation_name("Хранить полученные файлы, часов")
                .automation_id("keep-hours"),
        ));
        let folder = card(row(
            icon(Symbol::Folder),
            "Полученные файлы",
            &clip::downloads_dir().to_string_lossy(),
            StackPanel::new().orientation(Orientation::Horizontal).spacing(8.0).children((
                Button::new().content("Открыть папку").on_click(context.message(Message::OpenFolder)),
                Button::new()
                    .content("Удалить всё")
                    .on_click(context.message(Message::Ask("files")))
                    .automation_id("delete-files"),
            )),
        ));
        let about = card(row(
            Image::new()
                .source_data(EncodedImage::from_static(include_bytes!("../../assets/clipsync.png")))
                .width(32.0)
                .height(32.0),
            &format!("ClipSync {}", env!("CARGO_PKG_VERSION")),
            "Буфер обмена между телефоном и компьютерами по локальной сети, без облака",
            HyperlinkButton::new().content("GitHub").on_click(context.message(Message::OpenProject)),
        ));
        stack((
            heading("Синхронизация"),
            sensitive,
            name,
            heading("Файлы"),
            keep,
            folder,
            heading("Программа"),
            autostart,
            about,
        ))
    }

    fn log(&self, context: Context) -> View {
        let lines = journal::lines(SHOWN_LINES);
        let text: Vec<_> = lines.iter().map(|(at, s)| format!("{}  {s}\n", clock(*at, true))).collect();
        let buttons = StackPanel::new().orientation(Orientation::Horizontal).spacing(8.0).children((
            Button::new()
                .content("Копировать")
                .on_click(context.message(Message::CopyLog))
                .automation_id("log-copy"),
            Button::new()
                .content("Очистить")
                .on_click(context.message(Message::ClearLog))
                .automation_id("log-clear"),
        ));
        let text = if text.is_empty() { "Пусто".into() } else { text.concat() };
        stack((
            buttons,
            card(
                TextBlock::new()
                    .text(text.trim_end())
                    .font_family("Consolas")
                    .font_size(12.0)
                    .text_wrapping(TextWrapping::Wrap)
                    .is_text_selection_enabled(true)
                    .automation_id("log"),
            ),
        ))
    }

    fn dialog(&self, context: Context) -> ContentDialog {
        let (title, text, yes) = match self.question {
            Some(Question::DeleteFiles) => (
                "Удалить полученные файлы?",
                "Все файлы из папки «Загрузки\\ClipSync» будут удалены без возможности восстановления.",
                "Удалить",
            ),
            Some(Question::ClearHistory) => (
                "Очистить историю?",
                "Все записи будут удалены с этого компьютера без возможности восстановления.",
                "Очистить",
            ),
            _ => (
                "Создать новый токен?",
                "Все подключённые устройства отключатся, пока вы не введёте на них новый токен.",
                "Создать",
            ),
        };
        ContentDialog::new()
            .is_open(self.question.is_some())
            .title(title)
            .content(TextBlock::new().text(text).text_wrapping(TextWrapping::Wrap))
            .primary_button_text(yes)
            .close_button_text("Отмена")
            .default_button(ContentDialogButton::Close)
            .on_closed(context.callback(|r| Message::Answered(r == ContentDialogResult::Primary)))
    }
}

// MARK: - Building blocks

const GREEN: Color = Color::rgb(34, 166, 98);
const YELLOW: Color = Color::rgb(222, 158, 20);
const RED: Color = Color::rgb(214, 64, 64);
const GRAY: Color = Color::rgb(140, 140, 140);

fn stack(children: impl IntoViews) -> View {
    StackPanel::new().spacing(12.0).children(children).into()
}

fn card(content: impl Into<View>) -> Border {
    Border::new()
        .background(ThemeBrush::CardBackground)
        .border_brush(ThemeBrush::CardStroke)
        .border_thickness(1.0)
        .corner_radius(8.0)
        .padding(Thickness::xy(16.0, 12.0))
        .content(content)
}

/// Picture, two lines of text, and a control on the right.
fn row(picture: impl Into<View>, title: &str, sub: &str, control: impl Into<View>) -> Grid {
    let middle = |v: View, column| {
        Border::new()
            .grid_column(column)
            .vertical_alignment(VerticalAlignment::Center)
            .content(v)
    };
    let text = StackPanel::new().spacing(2.0).children((
        TextBlock::new().text(title).text_trimming(TextTrimming::CharacterEllipsis),
        note(sub),
    ));
    Grid::new()
        .columns([GridLength::Auto, GridLength::STAR, GridLength::Auto])
        .column_spacing(16.0)
        .children((middle(picture.into(), 0), middle(text.into(), 1), middle(control.into(), 2)))
}

fn heading(text: &str) -> TextBlock {
    strong(text).margin(Thickness::new(0.0, 8.0, 0.0, 0.0))
}

fn strong(text: &str) -> TextBlock {
    TextBlock::new().text(text).font_weight(FontWeight::SEMI_BOLD)
}

fn note(text: &str) -> TextBlock {
    TextBlock::new()
        .text(text)
        .font_size(12.0)
        .opacity(0.7)
        .text_wrapping(TextWrapping::Wrap)
}

fn icon(symbol: Symbol) -> SymbolIcon {
    SymbolIcon::new().symbol(symbol)
}

fn dot(color: Color) -> Border {
    Border::new()
        .background(color)
        .corner_radius(6.0)
        .width(12.0)
        .height(12.0)
        .margin(Thickness::xy(4.0, 0.0))
}

fn stat(label: &str, count: u32, size: u64) -> Border {
    card(StackPanel::new().children((
        note(label),
        TextBlock::new()
            .text(count.to_string())
            .font_size(24.0)
            .font_weight(FontWeight::SEMI_BOLD),
        note(&bytes(size)),
    )))
}

fn device_card(ip: IpAddr, d: &Device) -> Border {
    let online = is_online(d);
    let seen = if online { "на связи".into() } else { format!("был на связи {}", ago(d.last_seen)) };
    const LAPTOP: &str = "\u{E7F8}";
    let picture: View = if d.computer {
        FontIcon::new().glyph(LAPTOP).font_size(20.0).into()
    } else {
        icon(Symbol::CellPhone).into()
    };
    let counts = format!("↑ {}   ↓ {}", d.took, d.gave);
    card(row(
        picture,
        &name(ip, d),
        &format!("{ip} · {seen}"),
        StackPanel::new().orientation(Orientation::Horizontal).spacing(12.0).children((
            note(&counts).vertical_alignment(VerticalAlignment::Center),
            dot(if online { GREEN } else { GRAY }),
        )),
    ))
}

// MARK: - Text

fn name(ip: IpAddr, d: &Device) -> String {
    match (d.name.is_empty(), d.computer) {
        (false, _) => d.name.clone(),
        (true, true) => format!("Компьютер {ip}"),
        (true, false) => format!("Телефон {ip}"),
    }
}

fn bytes(n: u64) -> String {
    match n {
        0..1024 => format!("{n} Б"),
        1024..1_048_576 => format!("{:.1} КБ", n as f64 / 1024.0),
        _ => format!("{:.1} МБ", n as f64 / 1_048_576.0),
    }
}

fn ago(t: SystemTime) -> String {
    match t.elapsed().unwrap_or_default().as_secs() {
        s @ 0..60 => format!("{s} с назад"),
        s @ 60..3600 => format!("{} мин назад", s / 60),
        s @ 3600..86_400 => format!("{} ч назад", s / 3600),
        s => format!("{} дн назад", s / 86_400),
    }
}

fn clock(t: SystemTime, seconds: bool) -> String {
    let (s, day) = win::local_time(t);
    let time = if seconds {
        format!("{:02}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{:02}:{:02}", s / 3600, s / 60 % 60)
    };
    match win::local_time(SystemTime::now()).1 - day {
        0 => time,
        1 => format!("вчера {time}"),
        n => format!("{n} дн назад {time}"),
    }
}

// MARK: - Pictures

fn png(data: &[u8], w: u32, h: u32, color: image::ColorType) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    image::codecs::png::PngEncoder::new(&mut out)
        .write_image(data, w, h, color.into())
        .ok()?;
    Some(out)
}

fn qr_png(text: &str) -> EncodedImage {
    const SCALE: usize = 8;
    const MARGIN: usize = 2;
    let code = qrcode::QrCode::new(text).expect("a token fits into a QR code");
    let n = code.width();
    let side = (n + 2 * MARGIN) * SCALE;
    let mut pixels = vec![255u8; side * side];
    for (i, color) in code.to_colors().into_iter().enumerate() {
        if color == qrcode::Color::Dark {
            let (x, y) = ((i % n + MARGIN) * SCALE, (i / n + MARGIN) * SCALE);
            for line in y..y + SCALE {
                pixels[line * side + x..][..SCALE].fill(0);
            }
        }
    }
    let side = side as u32;
    EncodedImage::new(png(&pixels, side, side, image::ColorType::L8).expect("writing to memory"))
}

fn thumbnail(data: &[u8]) -> Option<Vec<u8>> {
    let small = image::load_from_memory(data).ok()?.thumbnail(144, 108).to_rgba8();
    png(&small, small.width(), small.height(), image::ColorType::Rgba8)
}

fn local_address() -> Option<IpAddr> {
    let sock = UdpSocket::bind("0.0.0.0:0").ok()?;
    sock.connect("1.1.1.1:80").ok()?; // sends nothing, only picks the route
    Some(sock.local_addr().ok()?.ip())
}
