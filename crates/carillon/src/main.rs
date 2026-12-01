#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]
//! Carillon: amigos, mensagens e arquivos de PC para PC.

mod account;
mod guild_ui;
mod style;
mod ui;
mod update;
mod autostart;
mod screen_ui;
mod party_ui;
mod phone_ui;
mod fun_ui;
mod msg_ui;
mod thumbs;
mod tray;
mod voice_ui;

use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

use carillon_core::guild::{ChannelId, GuildId, GuildMsg, GuildState};

use carillon_core::{Config, EndpointId, Event, Friend, FriendState, Message, MsgId, MsgStatus, Node, is_image};
use iced::{
    Alignment, Element, Length, Size, Subscription, Task, alignment,
    futures::SinkExt,
    widget::{
        Column, button, center, column, container, image, mouse_area, opaque, operation, progress_bar,
        row, scrollable, space, stack, text, text_input, toggler, tooltip,
    },
    window,
};
use style::*;
use ui::{BOLD, ICONS, MEDIUM, SEMIBOLD, avatar, avatar_presence, icon};

pub(crate) const COMPOSER: &str = "composer";
const ADD_INPUT: &str = "add-friend";
pub(crate) const MSG_LOG: &str = "msg-log";
/// Mensagens carregadas ao abrir uma conversa (e a cada vez que se chega no topo).
pub(crate) const MSG_PAGE: usize = 60;
pub(crate) const DEFAULT_DEV: &str = "Padrão do sistema";

pub fn main() -> iced::Result {
    update::remember_exe();
    // uma instância só: a segunda chama a primeira para a frente e sai
    let data_dir = carillon_core::Config::from_env().data_dir;
    if std::env::var_os("RUST_LOG").is_some() {
        tracing_subscriber::fmt()
            .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
            .init();
    } else {
        // sem RUST_LOG: registro em <dados>/carillon.log (para diagnosticar no PC dos outros)
        let _ = std::fs::create_dir_all(&data_dir);
        let path = data_dir.join("carillon.log");
        if std::fs::metadata(&path).is_ok_and(|m| m.len() > 5 << 20) {
            let _ = std::fs::rename(&path, data_dir.join("carillon.old.log"));
        }
        if let Ok(f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
            tracing_subscriber::fmt()
                .with_env_filter(tracing_subscriber::EnvFilter::new(
                    "warn,carillon=info,carillon_screen=info,carillon_watch=info,carillon_voice=info,carillon_phone=info",
                ))
                .with_ansi(false)
                .with_writer(std::sync::Mutex::new(f))
                .init();
            tracing::info!("Carillon {} iniciando ({})", env!("CARGO_PKG_VERSION"), std::env::consts::OS);
        }
    }
    // reiniciado pela atualização: espera a cópia antiga soltar a trava (em vez de
    // chamá-la para a frente e sair, o que deixava o app fechado ou travado)
    let restarted = std::env::args().any(|a| a == RESTARTED_ARG);
    match tray::single_instance(&data_dir, if restarted { Duration::from_secs(20) } else { Duration::ZERO }) {
        Ok(Some(i)) => {
            *INSTANCE.lock().unwrap() = Some(i);
        }
        Ok(None) => return Ok(()),
        Err(e) => eprintln!("trava de instância: {e}"),
    }
    iced::daemon(App::boot, App::update, App::view_window)
        .title(|s: &App, _| s.title())
        .theme(|_: &App, _| style::theme())
        .subscription(App::subscription)
        .font(include_bytes!("../assets/fonts/Inter-Regular.ttf").as_slice())
        .font(include_bytes!("../assets/fonts/Inter-Medium.ttf").as_slice())
        .font(include_bytes!("../assets/fonts/Inter-SemiBold.ttf").as_slice())
        .font(include_bytes!("../assets/fonts/Inter-Bold.ttf").as_slice())
        .default_font(ui::INTER)
        .run()
}

static INSTANCE: std::sync::Mutex<Option<tray::Instance>> = std::sync::Mutex::new(None);
const RESTARTED_ARG: &str = "--reiniciado";

/// Saindo: se alguma thread (áudio, captura, bandeja...) segurar o processo, sai à força
/// depois de alguns segundos em vez de ficar uma janela congelada.
fn exit_watchdog() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        std::thread::spawn(|| {
            std::thread::sleep(Duration::from_secs(6));
            tracing::warn!("saída demorando: encerrando à força");
            std::process::exit(0);
        });
    });
}

fn main_window() -> window::Settings {
    window::Settings {
        size: Size::new(1180.0, 760.0),
        min_size: Some(Size::new(880.0, 560.0)),
        icon: window::icon::from_file_data(include_bytes!("../assets/icon-256.png"), None).ok(),
        exit_on_close_request: false,
        #[cfg(target_os = "linux")]
        platform_specific: window::settings::PlatformSpecific { application_id: "carillon".into(), ..Default::default() },
        ..Default::default()
    }
}

/// O que fazer ao fechar a janela (configuração `close.action`).
const CLOSE_OPTS: [&str; 3] = ["Perguntar", "Minimizar para a bandeja", "Fechar o Carillon"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tab {
    Online,
    All,
    Pending,
    Add,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum View {
    Friends(Tab),
    Dm(EndpointId),
    Channel(GuildId, ChannelId),
}

#[derive(Debug, Clone)]
struct Draft {
    nick: String,
    avatar: Option<Vec<u8>>,
    avatar_handle: Option<image::Handle>,
    no_relay: bool,
    hide_ip: bool,
    upnp: bool,
    error: Option<String>,
    voice_in: String,
    voice_out: String,
    camera: String,
    cams: Vec<String>,
    close_action: String,
    autostart: bool,
    noise: bool,
    echo: bool,
    ins: Vec<String>,
    outs: Vec<String>,
    /// Subformulário de segurança aberto.
    sec: Option<Sec>,
    pw1: String,
    pw2: String,
    phrase: String,
    sec_msg: Option<Result<String, String>>,
    busy: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Sec {
    Export,
    Revoke,
}

#[derive(Debug, Clone)]
enum Msg {
    NodeReady(Node),
    NodeFailed(String),
    Node(Event),
    Tick,
    Window(window::Event),
    WindowClosed(window::Id),
    Tray(tray::TrayEvent),
    /// Resposta do "fechar ou minimizar?": true = bandeja.
    CloseChoice(bool),
    CloseRemember(bool),
    DraftClose(String),
    DraftAutostart(bool),
    Shot(window::Screenshot),

    Open(View),
    AddCode(String),
    AddFriend,
    PasteCode,
    Pasted(Option<String>),
    Accept(EndpointId),
    AskRemove(EndpointId),
    Remove(EndpointId),
    CopyCode,

    Composer(String),
    Editor(iced::widget::text_editor::Action),
    Fun(fun_ui::FMsg),
    ThumbReady(String, bool),
    LogScrolled(iced::widget::scrollable::Viewport),
    Send,
    Attach,
    Picked(Vec<PathBuf>),
    PasteKey,
    Clipboard(Clip),
    RemoveAttachment(usize),
    Escape,
    Sent(Result<(), String>),
    Hover(Option<MsgId>),
    X(msg_ui::XMsg),
    Unhover(MsgId),
    Delete(MsgId),
    CopyText(String),
    SaveFile(MsgId),
    OpenPath(PathBuf),
    Reveal(PathBuf),

    OpenSettings,
    CloseModal,
    DraftNick(String),
    DraftRelay(bool),
    DraftHideIp(bool),
    DraftUpnp(bool),
    PickAvatar,
    AvatarPicked(Option<PathBuf>),
    AvatarMade(Result<Vec<u8>, String>),
    SaveDraft,
    DismissToast(u64),
    Acct(account::AcctMsg),
    SecOpen(Option<Sec>),
    SecPw1(String),
    SecPw2(String),
    SecPhrase(String),
    SecExport,
    SecExportTo(Option<PathBuf>),
    SecRevoke,
    SecDone(Result<String, String>),
    UpdCheck(bool),
    UpdChecked(Result<Option<carillon_core::release::Manifest>, String>),
    UpdInstall,
    UpdProgress(update::Progress),
    UpdRestart,
    SetAutoUpdate(bool),
    G(guild_ui::GMsg),
    V(voice_ui::VMsg),
    S(screen_ui::SMsg),
    P(party_ui::PMsg),
    Ph(phone_ui::PhMsg),
    DraftVoiceIn(String),
    DraftCamera(String),
    DraftVoiceOut(String),
    DraftNoise(bool),
    DraftEcho(bool),
}

/// O que havia na área de transferência no Ctrl+V.
#[derive(Debug, Clone)]
enum Clip {
    Image(PathBuf),
    /// Imagem copiada de uma página: o endereço original pode ser um GIF animado (a
    /// imagem na área de transferência é só o primeiro quadro, em PNG).
    ImageFrom(PathBuf, String),
    /// Link colado que parece GIF (tenor, giphy, .gif...).
    GifLink(String),
    /// Só HTML com uma `<img>` (sem a imagem em si): usa se for GIF.
    HtmlImg(String),
    Files(Vec<PathBuf>),
    Nothing,
    Error(String),
}

/// Arquivo esperando o Enter, mostrado acima da caixa de mensagem.
struct Attachment {
    path: PathBuf,
    name: String,
    size: u64,
    thumb: Option<(image::Handle, f32, f32)>,
    /// Imagem colada que só existe por causa do Ctrl+V (apaga se removida).
    temporary: bool,
}

fn read_clipboard(dir: &std::path::Path) -> Clip {
    let mut cb = match arboard::Clipboard::new() {
        Ok(c) => c,
        Err(e) => return Clip::Error(e.to_string()),
    };
    if let Ok(files) = cb.get().file_list() {
        let files: Vec<PathBuf> = files.into_iter().filter(|p| p.is_file()).collect();
        if !files.is_empty() {
            return Clip::Files(files);
        }
    }
    let html_src = cb.get().html().ok().and_then(|h| fun_ui::img_src(&h));
    if let Ok(t) = cb.get_text()
        && fun_ui::gif_link(t.trim())
    {
        return Clip::GifLink(t.trim().to_string());
    }
    match cb.get_image() {
        Ok(img) => {
            let Some(buf) =
                ::image::RgbaImage::from_raw(img.width as u32, img.height as u32, img.bytes.into_owned())
            else {
                return Clip::Error("imagem inválida".into());
            };
            if let Err(e) = std::fs::create_dir_all(dir) {
                return Clip::Error(e.to_string());
            }
            let name = chrono::Local::now().format("imagem-colada-%Y%m%d-%H%M%S.png").to_string();
            let path = dir.join(name);
            match buf.save(&path) {
                Ok(()) => match html_src {
                    Some(src) => Clip::ImageFrom(path, src),
                    None => Clip::Image(path),
                },
                Err(e) => Clip::Error(e.to_string()),
            }
        }
        Err(_) => match html_src {
            Some(src) => Clip::HtmlImg(src),
            None => Clip::Nothing,
        },
    }
}

struct Toast {
    id: u64,
    text: String,
    at: Instant,
    danger: bool,
}

enum Modal {
    Settings(Draft),
    Account(Box<account::AccountFlow>),
    ConfirmRemove(EndpointId),
    Guild(guild_ui::GModal),
    CloseAsk { remember: bool },
}

#[derive(Default)]
struct App {
    node: Option<Node>,
    booted: Option<Instant>,
    relaunching: bool,
    /// Janela principal (None = escondido na bandeja).
    pub(crate) window: Option<window::Id>,
    /// O sistema tem bandeja (dá para minimizar para lá).
    tray: bool,
    boot_error: Option<String>,
    relay: Option<bool>,
    me_nick: String,
    me_avatar: Option<image::Handle>,
    my_code: String,

    friends: Vec<Friend>,
    online: HashSet<EndpointId>,
    avatars: HashMap<EndpointId, (usize, image::Handle)>,
    path: Option<(bool, Duration)>,

    view: Option<View>,
    add_code: String,
    add_status: Option<Result<String, String>>,
    composer: String,
    /// Caixa de texto de várias linhas (o texto "oficial" continua em `composer`).
    editor: iced::widget::text_editor::Content,
    /// O que o editor tem hoje (para saber quando `composer` mudou por fora).
    editor_text: String,
    /// Imagens do chat esperando miniatura.
    thumb_queue: Vec<String>,
    /// Quantas mensagens da conversa aberta estão carregadas (cresce ao rolar para cima).
    msg_limit: usize,
    /// Tem mais mensagens antigas para carregar?
    msg_more: bool,
    fun: fun_ui::FunUi,
    messages: Vec<Message>,
    media: HashMap<String, (image::Handle, f32, f32)>,
    progress: HashMap<MsgId, (u64, u64)>,
    typing: HashMap<EndpointId, Instant>,
    hovered: Option<MsgId>,
    /// Responder, selecionar texto, cartões de convite.
    x: msg_ui::MsgExtras,
    attachments: Vec<Attachment>,
    dragging: bool,
    focused: bool,

    modal: Option<Modal>,
    guilds: Vec<Arc<GuildState>>,
    gunread: HashMap<GuildId, HashMap<ChannelId, u32>>,
    last_channel: HashMap<GuildId, ChannelId>,
    gmessages: Vec<GuildMsg>,
    gtyping: HashMap<(GuildId, ChannelId, EndpointId), Instant>,
    icons: HashMap<GuildId, (usize, image::Handle)>,
    mavatars: HashMap<EndpointId, (usize, image::Handle)>,
    guild_menu: bool,
    hide_members: bool,
    /// Mensagem de guilda sendo editada no compositor.
    editing: Option<MsgId>,
    vc: voice_ui::VoiceUi,
    sc: screen_ui::ScreenUi,
    pt: party_ui::PartyUi,
    ph: phone_ui::PhoneUi,
    upd: Option<update::State>,
    upd_manual: bool,
    toasts: Vec<Toast>,
    toast_seq: u64,
}

fn node_worker() -> impl iced::futures::Stream<Item = Msg> {
    iced::stream::channel(256, async |mut out| {
        match Node::start(Config::from_env()).await {
            Ok((node, mut rx)) => {
                let _ = out.send(Msg::NodeReady(node)).await;
                while let Some(e) = rx.recv().await {
                    if out.send(Msg::Node(e)).await.is_err() {
                        break;
                    }
                }
            }
            Err(e) => {
                let _ = out.send(Msg::NodeFailed(format!("{e:#}"))).await;
            }
        }
        std::future::pending::<()>().await;
    })
}

impl App {
    fn boot() -> (Self, Task<Msg>) {
        let mut app = App { focused: true, booted: Some(Instant::now()), ..Default::default() };
        carillon_watch::init(carillon_core::Config::from_env().data_dir.join("youtube"));
        autostart::sync_version();
        let mut tasks = vec![];
        app.tray = tray::start();
        // `--minimized` (início com o sistema): fica só na bandeja
        let hidden = app.tray && std::env::args().any(|a| a == "--minimized");
        if !hidden {
            let (id, open) = window::open(main_window());
            app.window = Some(id);
            tasks.push(open.discard());
        }
        // Captura automática de tela (para testes e documentação).
        if std::env::var("CARILLON_SCREENSHOT").is_ok() {
            let delay: u64 = std::env::var("CARILLON_SCREENSHOT_DELAY")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(4);
            tasks.push(
                Task::future(async move { tokio::time::sleep(Duration::from_secs(delay)).await })
                    .then(|_| window::latest())
                    .and_then(window::screenshot)
                    .map(Msg::Shot),
            );
        }
        (app, Task::batch(tasks))
    }

    fn view_window(&self, _id: window::Id) -> Element<'_, Msg> {
        self.view()
    }

    /// Mostra a janela (reabre se estava na bandeja).
    pub(crate) fn show_window(&mut self) -> Task<Msg> {
        match self.window {
            Some(id) => Task::batch([window::minimize(id, false), window::gain_focus(id)]),
            None => {
                let (id, open) = window::open(main_window());
                self.window = Some(id);
                open.discard()
            }
        }
    }

    /// Fecha a janela e continua rodando na bandeja.
    fn hide_to_tray(&mut self) -> Task<Msg> {
        self.modal = None;
        self.sc.fullscreen = false;
        let Some(id) = self.window.take() else { return Task::none() };
        if let Some(n) = &self.node
            && !n.flag("tray.told", false)
        {
            let _ = n.set_flag("tray.told", true);
            notify("Carillon", "O Carillon continua aberto na bandeja do sistema. Para sair de vez, use \"Sair\" no ícone.");
        }
        window::close(id)
    }

    fn close_requested(&mut self) -> Task<Msg> {
        if !self.tray {
            return self.quit();
        }
        match self.node.as_ref().and_then(|n| n.setting("close.action")).as_deref() {
            Some("tray") => self.hide_to_tray(),
            Some("quit") => self.quit(),
            _ => {
                self.modal = Some(Modal::CloseAsk { remember: false });
                Task::none()
            }
        }
    }

    fn title(&self) -> String {
        let unread: u32 = self.friends.iter().map(|f| f.unread).sum();
        let pending = self.friends.iter().filter(|f| f.state == FriendState::Incoming).count() as u32;
        match unread + pending {
            0 => "Carillon".into(),
            n => format!("({n}) Carillon"),
        }
    }

    fn subscription(&self) -> Subscription<Msg> {
        Subscription::batch([
            Subscription::run(node_worker),
            iced::time::every(Duration::from_secs(1)).map(|_| Msg::Tick),
            iced::time::every(update::EVERY).map(|_| Msg::UpdCheck(false)),
            if self.vc.active() {
                iced::time::every(Duration::from_millis(100)).map(|_| Msg::V(voice_ui::VMsg::Tick))
            } else {
                Subscription::none()
            },
            if self.fun.ticking() && (self.focused || self.fun.decoding() || std::env::var_os("CARILLON_SCREENSHOT").is_some()) {
                iced::time::every(Duration::from_millis(50)).map(|_| Msg::Fun(fun_ui::FMsg::Tick))
            } else {
                Subscription::none()
            },
            if self.pt.active() {
                iced::time::every(Duration::from_millis(16)).map(|_| Msg::P(party_ui::PMsg::Tick))
            } else {
                Subscription::none()
            },
            if self.sc.watching() {
                iced::time::every(Duration::from_millis(16)).map(|_| Msg::S(screen_ui::SMsg::Tick))
            } else if self.sc.active() {
                iced::time::every(Duration::from_millis(500)).map(|_| Msg::S(screen_ui::SMsg::Tick))
            } else {
                Subscription::none()
            },
            tray::subscription().map(Msg::Tray),
            window::close_events().map(Msg::WindowClosed),
            iced::event::listen_with(|e, _, _| match e {
                iced::Event::Window(
                    w @ (window::Event::Focused
                    | window::Event::Unfocused
                    | window::Event::FileHovered(_)
                    | window::Event::FileDropped(_)
                    | window::Event::FilesHoveredLeft
                    | window::Event::CloseRequested),
                ) => Some(Msg::Window(w)),
                // posição do mouse e tamanho da janela para o menu de contexto (sem mensagem:
                // re-desenhar a cada movimento do mouse seria desperdício)
                iced::Event::Mouse(iced::mouse::Event::CursorMoved { position }) => {
                    msg_ui::set_cursor(position);
                    None
                }
                iced::Event::Window(window::Event::Resized(size)) => {
                    msg_ui::set_window_size(size);
                    None
                }
                iced::Event::Window(window::Event::Opened { size, .. }) => {
                    msg_ui::set_window_size(size);
                    None
                }
                iced::Event::Keyboard(iced::keyboard::Event::KeyPressed { key, modifiers, .. }) => match key.as_ref() {
                    iced::keyboard::Key::Character("v" | "V") if modifiers.command() => Some(Msg::PasteKey),
                    iced::keyboard::Key::Named(iced::keyboard::key::Named::Escape) => Some(Msg::Escape),
                    _ => None,
                },
                _ => None,
            }),
        ])
    }

    // ------------------------------------------------------------ dados

    fn reload_friends(&mut self) {
        let Some(n) = &self.node else { return };
        self.friends = n.friends();
        for f in &self.friends {
            let key = f.avatar.len() ^ f.avatar.iter().take(64).fold(0usize, |a, b| a.wrapping_mul(31) + *b as usize);
            if f.avatar.is_empty() {
                self.avatars.remove(&f.id);
            } else if self.avatars.get(&f.id).is_none_or(|(k, _)| *k != key) {
                self.avatars.insert(f.id, (key, image::Handle::from_bytes(f.avatar.clone())));
            }
        }
        self.online = self.friends.iter().filter(|f| n.is_online(&f.id)).map(|f| f.id).collect();
        let (nick, av) = n.me();
        self.me_nick = nick;
        self.me_avatar = (!av.is_empty()).then(|| image::Handle::from_bytes(av));
        self.my_code = n.my_code();
    }

    /// Imagem para o chat: a original se for pequena; senão a miniatura (gerada em segundo
    /// plano; até lá, um espaço vazio do mesmo tamanho).
    pub(crate) fn media_handle(&mut self, p: &str, w: u32, h: u32) -> image::Handle {
        let Some(n) = &self.node else { return image::Handle::from_path(p) };
        if fun_ui::is_gif(p) || !thumbs::needed(w, h) {
            return image::Handle::from_path(p);
        }
        let t = thumbs::path_for(n.data_dir(), std::path::Path::new(p));
        if t.exists() {
            return image::Handle::from_path(t);
        }
        if !self.thumb_queue.iter().any(|x| x == p) {
            self.thumb_queue.push(p.to_string());
        }
        image::Handle::from_rgba(1, 1, vec![0, 0, 0, 0])
    }

    /// Gera as miniaturas que faltam (uma tarefa por imagem, fora da tela).
    fn make_thumbs(&mut self) -> Task<Msg> {
        let Some(n) = &self.node else { return Task::none() };
        let dir = n.data_dir().to_path_buf();
        Task::batch(self.thumb_queue.drain(..).map(|p| {
            let dir = dir.clone();
            Task::future(async move {
                let p2 = p.clone();
                let ok = tokio::task::spawn_blocking(move || {
                    let src = std::path::Path::new(&p2);
                    thumbs::make(src, &thumbs::path_for(&dir, src)).map_err(|e| tracing::warn!("miniatura de {p2}: {e:#}")).is_ok()
                })
                .await
                .unwrap_or(false);
                Msg::ThumbReady(p, ok)
            })
        }))
    }

    fn reload_messages(&mut self) {
        if matches!(self.view, Some(View::Channel(..))) {
            return self.reload_gmessages();
        }
        let (Some(n), Some(View::Dm(peer))) = (&self.node, self.view) else { return };
        self.messages = n.messages(&peer, self.msg_limit.max(MSG_PAGE));
        self.msg_more = self.messages.len() >= self.msg_limit.max(MSG_PAGE);
        self.gmessages.clear();
        self.refresh_invites();
        let paths: Vec<String> = self.messages.iter().filter(|m| m.file.as_ref().is_some_and(|f| is_image(&f.name))).filter_map(|m| m.file_path.clone()).collect();
        // imagens de outras conversas saem da memória
        self.media.retain(|k, _| paths.contains(k));
        for p in &paths {
            if !self.media.contains_key(p)
                && let Ok((w, h)) = ::image::image_dimensions(p)
            {
                // Cabe em 420×320 sem ampliar.
                let s = (420.0 / w as f32).min(320.0 / h as f32).min(1.0);
                let h0 = self.media_handle(p, w, h);
                self.media.insert(p.clone(), (h0, w as f32 * s, h as f32 * s));
            }
        }
    }

    fn add_attachments(&mut self, paths: Vec<PathBuf>) {
        let temp_dir = self.node.as_ref().map(|n| n.data_dir().join("enviados"));
        for path in paths {
            if self.attachments.iter().any(|a| a.path == path) {
                continue;
            }
            let Ok(meta) = std::fs::metadata(&path) else { continue };
            if !meta.is_file() {
                self.toast("Pastas ainda não podem ser enviadas; mande os arquivos.");
                continue;
            }
            let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let thumb = if is_image(&name) {
                ::image::image_dimensions(&path).ok().map(|(w, h)| {
                    let s = (150.0 / w as f32).min(110.0 / h as f32).min(1.0);
                    // prévia pequena (uma foto grande inteira pesa dezenas de MB)
                    let hd = if thumbs::needed(w, h) {
                        ::image::open(&path)
                            .ok()
                            .map(|i| {
                                let t = i.thumbnail(300, 220).to_rgba8();
                                image::Handle::from_rgba(t.width(), t.height(), t.into_raw())
                            })
                            .unwrap_or_else(|| image::Handle::from_path(&path))
                    } else {
                        image::Handle::from_path(&path)
                    };
                    (hd, w as f32 * s, h as f32 * s)
                })
            } else {
                None
            };
            let temporary = temp_dir.as_ref().is_some_and(|d| path.starts_with(d))
                && name.starts_with("imagem-colada-");
            self.attachments.push(Attachment { path, name, size: meta.len(), thumb, temporary });
        }
        if self.attachments.len() > 10 {
            self.attachments.truncate(10);
            self.toast("Até 10 arquivos por vez.");
        }
    }

    fn toast(&mut self, t: impl Into<String>) {
        self.toast_seq += 1;
        self.toasts.push(Toast { id: self.toast_seq, text: t.into(), at: Instant::now(), danger: false });
        if self.toasts.len() > 4 {
            self.toasts.remove(0);
        }
    }

    /// Aviso de segurança: vermelho e fica até fechar.
    fn alert(&mut self, t: String) {
        self.toast_seq += 1;
        self.toasts.push(Toast { id: self.toast_seq, text: t, at: Instant::now(), danger: true });
        notify("Carillon: atenção", &self.toasts.last().unwrap().text.clone());
    }

    fn friend(&self, id: &EndpointId) -> Option<&Friend> {
        self.friends.iter().find(|f| f.id == *id)
    }

    fn open_view(&mut self, v: View) -> Task<Msg> {
        self.sc.show_room = false;
        if self.view != Some(v) {
            self.msg_limit = MSG_PAGE;
        }
        // a atividade aberta continua no topo; expandida, recolhe para mostrar o que foi aberto
        self.pt.expanded = false;
        if self.view != Some(v) {
            // Anexos não "vazam" para outra conversa.
            for a in self.attachments.drain(..) {
                if a.temporary {
                    let _ = std::fs::remove_file(&a.path);
                }
            }
        }
        if self.view != Some(v) {
            self.x.replying = None;
            self.x.selecting = None;
        }
        self.x.menu = None;
        self.view = Some(v);
        self.hovered = None;
        if !matches!(v, View::Channel(..)) {
            self.guild_menu = false;
            self.editing = None;
        }
        match v {
            View::Channel(g, ch) => self.opened_channel(g, ch),
            View::Dm(peer) => {
                if let Some(n) = &self.node {
                    n.mark_read(&peer);
                    self.path = n.path_info(&peer);
                }
                self.composer.clear();
                self.reload_messages();
                Task::batch([operation::focus(COMPOSER), to_bottom()])
            }
            View::Friends(Tab::Add) => operation::focus(ADD_INPUT),
            _ => Task::none(),
        }
    }

    /// Reabre o app (depois de importar backup: troca a identidade do aparelho).
    fn relaunch(&self) -> Task<Msg> {
        self.stop_media_for_exit();
        exit_watchdog();
        let node = self.node.clone();
        Task::future(async move {
            if let Some(n) = node {
                let _ = tokio::time::timeout(Duration::from_secs(2), n.shutdown()).await;
            }
            // solta a trava de instância; a cópia nova espera por ela
            INSTANCE.lock().unwrap().take();
            if let Some(exe) = update::exe() {
                let mut c = std::process::Command::new(exe);
                c.arg(RESTARTED_ARG);
                // AppImage: a cópia nova não pode herdar o ponto de montagem da antiga
                c.env_remove("APPIMAGE").env_remove("APPDIR").env_remove("ARGV0").env_remove("OWD").env_remove("CARILLON_TEST_RELAUNCH");
                if let Err(e) = c.spawn() {
                    tracing::warn!("reiniciar: {e}");
                }
            }
        })
        .then(|_| iced::exit())
    }

    fn stop_media_for_exit(&self) {
        if let Some(s) = &self.sc.sharer {
            s.stop();
        }
        if let Some(c) = &self.sc.camera {
            c.stop();
        }
        if let Some(n) = &self.node {
            n.voice_leave();
        }
        if let Some(e) = &self.vc.engine {
            e.stop();
        }
    }

    /// Avisa os amigos (fecha as conexões) antes de sair.
    fn quit(&self) -> Task<Msg> {
        self.stop_media_for_exit();
        exit_watchdog();
        match self.node.clone() {
            Some(n) => Task::future(async move {
                let _ = tokio::time::timeout(Duration::from_secs(2), n.shutdown()).await;
            })
            .then(|_| iced::exit()),
            None => iced::exit(),
        }
    }

    fn draft(&self) -> Draft {
        Draft {
            nick: self.me_nick.clone(),
            avatar: None,
            avatar_handle: self.me_avatar.clone(),
            no_relay: self.node.as_ref().is_some_and(|n| n.no_relay()),
            hide_ip: self.node.as_ref().is_some_and(|n| n.hide_ip()),
            upnp: self.node.as_ref().is_some_and(|n| n.upnp()),
            error: None,
            autostart: autostart::enabled(),
            close_action: match self.node.as_ref().and_then(|n| n.setting("close.action")).as_deref() {
                Some("tray") => CLOSE_OPTS[1],
                Some("quit") => CLOSE_OPTS[2],
                _ => CLOSE_OPTS[0],
            }
            .to_string(),
            voice_in: self.node.as_ref().and_then(|n| n.setting("voice.in")).filter(|s| !s.is_empty()).unwrap_or_else(|| DEFAULT_DEV.into()),
            voice_out: self.node.as_ref().and_then(|n| n.setting("voice.out")).filter(|s| !s.is_empty()).unwrap_or_else(|| DEFAULT_DEV.into()),
            noise: self.node.as_ref().is_none_or(|n| n.flag("voice.noise", true)),
            echo: self.node.as_ref().is_none_or(|n| n.flag("voice.echo", true)),
            ins: std::iter::once(DEFAULT_DEV.to_string()).chain(carillon_voice::input_devices()).collect(),
            outs: std::iter::once(DEFAULT_DEV.to_string()).chain(carillon_voice::output_devices()).collect(),
            camera: self.node.as_ref().and_then(|n| n.setting("camera.dev")).filter(|s| !s.is_empty()).unwrap_or_else(|| DEFAULT_DEV.into()),
            cams: std::iter::once(DEFAULT_DEV.to_string()).chain(carillon_screen::camera::cameras()).collect(),
            sec: None,
            pw1: String::new(),
            pw2: String::new(),
            phrase: String::new(),
            sec_msg: None,
            busy: false,
        }
    }

    // ------------------------------------------------------------ update

    fn update(&mut self, msg: Msg) -> Task<Msg> {
        let mut t = self.update_inner(msg);
        if !self.thumb_queue.is_empty() {
            t = Task::batch([t, self.make_thumbs()]);
        }
        // `composer` mudou por fora (enviar, citar, editar, menção...): o editor acompanha
        if self.composer != self.editor_text {
            self.editor = iced::widget::text_editor::Content::with_text(&self.composer);
            self.editor.perform(iced::widget::text_editor::Action::Move(iced::widget::text_editor::Motion::DocumentEnd));
            self.editor_text = self.composer.clone();
        }
        t
    }

    fn update_inner(&mut self, msg: Msg) -> Task<Msg> {
        match msg {
            Msg::Fun(m) => self.update_fun(m),
            Msg::X(m) => self.update_extras(m),
            Msg::LogScrolled(v) => {
                // a lista é ancorada embaixo: o "invertido" é a distância até o topo
                if self.msg_more && v.absolute_offset_reversed().y < 400.0 {
                    self.msg_limit += MSG_PAGE;
                    self.reload_messages();
                    tracing::info!("mensagens: carregou mais (limite {})", self.msg_limit);
                }
                Task::none()
            }
            Msg::ThumbReady(p, ok) => {
                let Some(n) = &self.node else { return Task::none() };
                let t = thumbs::path_for(n.data_dir(), std::path::Path::new(&p));
                if let Some(e) = self.media.get_mut(&p) {
                    // falhou: usa o original mesmo
                    e.0 = image::Handle::from_path(if ok { t } else { PathBuf::from(&p) });
                }
                Task::none()
            }
            Msg::Editor(a) => {
                let edit = a.is_edit();
                self.editor.perform(a);
                if edit {
                    let t = self.editor.text();
                    self.editor_text = t.clone();
                    return self.update_inner(Msg::Composer(t));
                }
                Task::none()
            }
            Msg::NodeReady(node) => {
                let onboarded = node.onboarded();
                let phone = node.flag("phone.enabled", false);
                self.node = Some(node);
                self.reload_friends();
                self.reload_guilds();
                if phone {
                    self.phone_start();
                }
                let start = match std::env::var("CARILLON_START_VIEW").as_deref() {
                    Ok("add") => View::Friends(Tab::Add),
                    Ok("all") => View::Friends(Tab::All),
                    Ok("pending") => View::Friends(Tab::Pending),
                    Ok("call" | "ringing") => self
                        .friends
                        .iter()
                        .filter(|f| f.state == FriendState::Friend)
                        .max_by_key(|f| f.nick == "Sininho")
                        .map(|f| View::Dm(f.id))
                        .unwrap_or(View::Friends(Tab::Online)),
                    Ok(v) if v == "dm" || v.starts_with("dm-") => {
                        let want = std::env::var("CARILLON_DM_NICK").ok();
                        self.friends
                            .iter()
                            .filter(|f| f.state == FriendState::Friend)
                            .find(|f| want.as_ref().is_none_or(|w| &f.nick == w))
                            .map(|f| View::Dm(f.id))
                            .unwrap_or(View::Friends(Tab::Online))
                    }
                    _ => View::Friends(if self.friends.is_empty() { Tab::Add } else { Tab::Online }),
                };
                let has_account = self.node.as_ref().is_some_and(|n| n.has_account());
                if !has_account {
                    let (nick, av) = (self.me_nick.clone(), self.me_avatar.clone());
                    let nick = if onboarded { nick } else { String::new() };
                    let mut flow = account::AccountFlow::new(onboarded, nick, av);
                    if let Ok(v) = std::env::var("CARILLON_START_VIEW")
                        && let Some(step) = v.strip_prefix("acct-")
                    {
                        flow.jump(step);
                    }
                    self.modal = Some(Modal::Account(Box::new(flow)));
                } else if std::env::var("CARILLON_START_VIEW").as_deref() == Ok("settings") {
                    self.modal = Some(Modal::Settings(self.draft()));
                } else if std::env::var("CARILLON_START_VIEW").as_deref() == Ok("settings-phone") {
                    if self.ph.server.is_none() {
                        self.phone_start();
                    }
                    self.modal = Some(Modal::Settings(self.draft()));
                    let snap = iced::widget::operation::snap_to(
                        iced::widget::Id::new("settings-scroll"),
                        iced::widget::scrollable::RelativeOffset { x: 0.0, y: 0.62 },
                    );
                    return Task::batch([snap, self.open_view(start)]);
                }
                let mut open = self.open_view(start);
                if std::env::var("CARILLON_START_VIEW").as_deref() == Ok("call")
                    && let View::Dm(f) = start
                {
                    open = Task::batch([
                        open,
                        Task::future(tokio::time::sleep(Duration::from_secs(4))).map(move |_| Msg::V(voice_ui::VMsg::Call(f))),
                    ]);
                }
                if let Ok(v) = std::env::var("CARILLON_START_VIEW")
                    && (v == "voice" || v == "voice-vol" || v.starts_with("screen") || v.starts_with("camera") || v.starts_with("party") || v.starts_with("music"))
                    && let Some(s) = self.guilds.first().cloned()
                    && let Some(c) = s.channels.iter().find(|c| c.voice)
                {
                    let t = self.open_view(View::Channel(s.id, s.text_channels().next().map(|c| c.id).unwrap_or(c.id)));
                    let j = self.update_voice(voice_ui::VMsg::Join(carillon_core::Room::Channel(s.id, c.id)));
                    open = Task::batch([t, j]);
                }
                if let Ok(v) = std::env::var("CARILLON_START_VIEW")
                    && v.starts_with("guild")
                    && let Some(t) = self.guild_start_view(&v)
                {
                    open = t;
                }
                if let Ok(v) = std::env::var("CARILLON_START_VIEW")
                    && (v.ends_with("-reply") || v.ends_with("-select") || v.ends_with("-join") || v.ends_with("-menu") || v.ends_with("-image") || v.ends_with("-scroll"))
                {
                    let delay: u64 = std::env::var("CARILLON_TEST_DELAY_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(0);
                    open = if delay == 0 {
                        Task::batch([open, self.extras_test(&v)])
                    } else {
                        Task::batch([open, Task::future(tokio::time::sleep(Duration::from_millis(delay))).map(move |_| Msg::X(msg_ui::XMsg::Test(v.clone())))])
                    };
                }
                if update::enabled() {
                    open = Task::batch([
                        open,
                        Task::future(tokio::time::sleep(Duration::from_secs(4))).map(|_| Msg::UpdCheck(false)),
                    ]);
                }
                if std::env::var("CARILLON_TEST_PASTE").is_ok() {
                    // Simula um Ctrl+V depois de abrir (testes sem teclado).
                    return open.chain(
                        Task::future(tokio::time::sleep(Duration::from_secs(2))).map(|_| Msg::PasteKey),
                    );
                }
                open
            }
            Msg::UpdCheck(manual) => {
                if !update::enabled() {
                    if manual {
                        self.upd = Some(update::State::Failed("Esta compilação não se atualiza sozinha.".into()));
                    }
                    return Task::none();
                }
                if matches!(
                    self.upd,
                    Some(update::State::Checking | update::State::Downloading { .. } | update::State::Ready(_))
                ) {
                    return Task::none();
                }
                self.upd_manual = manual;
                self.upd = Some(update::State::Checking);
                Task::future(update::check()).map(|r| Msg::UpdChecked(r.map_err(|e| format!("{e:#}"))))
            }
            Msg::UpdChecked(r) => {
                tracing::info!("upd checked: {:?}", r.as_ref().map(|m| m.as_ref().map(|m| m.version.clone())));
                let manual = std::mem::take(&mut self.upd_manual);
                match r {
                    Ok(Some(m)) => {
                        let auto = self.node.as_ref().is_some_and(|n| n.flag("auto_update", true));
                        self.upd = Some(update::State::Available(m));
                        if (auto || manual) && !update::packaged() {
                            return self.update(Msg::UpdInstall);
                        }
                    }
                    Ok(None) => {
                        self.upd = Some(update::State::UpToDate);
                    }
                    Err(e) => {
                        tracing::warn!("atualização: {e}");
                        self.upd = if manual { Some(update::State::Failed(e)) } else { None };
                    }
                }
                Task::none()
            }
            Msg::UpdInstall => {
                if update::packaged() {
                    let _ = opener::open(update::RELEASES_PAGE);
                    return Task::none();
                }
                let (Some(update::State::Available(m)), Some(n)) = (self.upd.clone(), self.node.as_ref()) else {
                    return Task::none();
                };
                self.upd = Some(update::State::Downloading { version: m.version.clone(), done: 0, total: 0 });
                Task::run(update::install(m, n.data_dir().to_path_buf()), Msg::UpdProgress)
            }
            Msg::UpdProgress(p) => {
                if !matches!(p, update::Progress::Bytes(..)) {
                    tracing::info!("upd progress: {p:?}");
                }
                match p {
                    update::Progress::Bytes(done, total) => {
                        if let Some(update::State::Downloading { done: d, total: t, .. }) = &mut self.upd {
                            (*d, *t) = (done, total);
                        }
                    }
                    update::Progress::Done(Ok(v)) => {
                        self.toast(format!("Carillon {v} instalado. Reabra o app para usar a versão nova."));
                        self.upd = Some(update::State::Ready(v));
                    }
                    update::Progress::Done(Err(e)) => {
                        self.toast(format!("A atualização falhou: {e}"));
                        self.upd = Some(update::State::Failed(e));
                    }
                }
                Task::none()
            }
            Msg::UpdRestart => self.relaunch(),
            Msg::G(m) => self.update_guild(m),
            Msg::V(m) => self.update_voice(m),
            Msg::Tray(tray::TrayEvent::Open) => self.show_window(),
            Msg::Tray(tray::TrayEvent::Quit) => self.quit(),
            Msg::WindowClosed(id) => {
                if self.window == Some(id) {
                    self.window = None;
                    self.sc.fullscreen = false;
                }
                Task::none()
            }
            Msg::CloseRemember(v) => {
                if let Some(Modal::CloseAsk { remember }) = &mut self.modal {
                    *remember = v;
                }
                Task::none()
            }
            Msg::CloseChoice(to_tray) => {
                if let Some(Modal::CloseAsk { remember: true }) = self.modal
                    && let Some(n) = &self.node
                {
                    let _ = n.set_setting("close.action", Some(if to_tray { "tray" } else { "quit" }));
                }
                self.modal = None;
                if to_tray { self.hide_to_tray() } else { self.quit() }
            }
            Msg::DraftAutostart(v) => {
                if let Some(Modal::Settings(d)) = &mut self.modal {
                    d.autostart = v;
                }
                Task::none()
            }
            Msg::DraftClose(v) => {
                if let Some(Modal::Settings(d)) = &mut self.modal {
                    d.close_action = v;
                }
                Task::none()
            }
            Msg::S(m) => self.update_screen(m),
            Msg::P(m) => self.update_party(m),
            Msg::Ph(m) => self.update_phone(m),
            Msg::DraftCamera(v) => {
                if let Some(Modal::Settings(d)) = &mut self.modal {
                    d.camera = v;
                }
                Task::none()
            }
            Msg::DraftVoiceIn(v) => {
                if let Some(Modal::Settings(d)) = &mut self.modal {
                    d.voice_in = v;
                }
                Task::none()
            }
            Msg::DraftVoiceOut(v) => {
                if let Some(Modal::Settings(d)) = &mut self.modal {
                    d.voice_out = v;
                }
                Task::none()
            }
            Msg::DraftEcho(v) => {
                if let Some(Modal::Settings(d)) = &mut self.modal {
                    d.echo = v;
                }
                Task::none()
            }
            Msg::DraftNoise(v) => {
                if let Some(Modal::Settings(d)) = &mut self.modal {
                    d.noise = v;
                }
                Task::none()
            }
            Msg::SetAutoUpdate(v) => {
                if let Some(n) = &self.node {
                    let _ = n.set_flag("auto_update", v);
                }
                Task::none()
            }
            Msg::NodeFailed(e) => {
                self.boot_error = Some(e);
                Task::none()
            }
            Msg::Node(e) => self.on_event(e),
            Msg::Tick => {
                self.phone_tick();
                let party = Task::batch([self.party_tick(), self.scan_gif_avatars()]);
                // teste: troca para o celular no meio da chamada (como alguém faria nas Configurações)
                if let Ok(s) = std::env::var("CARILLON_TEST_SWITCH_PHONE")
                    && let Ok(s) = s.parse::<u64>()
                    && self.booted.is_some_and(|t| t.elapsed() > Duration::from_secs(s))
                    && let Some(n) = self.node.clone()
                    && n.setting("voice.in").as_deref() != Some(carillon_phone::MIC)
                {
                    tracing::info!("teste: trocando para o celular");
                    let _ = n.set_setting("voice.in", Some(carillon_phone::MIC));
                    let _ = n.set_setting("voice.out", Some(carillon_phone::SPEAKER));
                    self.apply_voice_devices();
                }
                // teste do "Reiniciar" (atualização) sem precisar de uma versão nova
                if let Ok(s) = std::env::var("CARILLON_TEST_RELAUNCH")
                    && let Ok(s) = s.parse::<u64>()
                    && self.booted.is_some_and(|t| t.elapsed() > Duration::from_secs(s))
                    && !self.relaunching
                {
                    self.relaunching = true;
                    return self.relaunch();
                }
                self.typing.retain(|_, t| t.elapsed() < Duration::from_secs(6));
                self.gtyping.retain(|_, t| t.elapsed() < Duration::from_secs(6));
                self.toasts.retain(|t| t.danger || t.at.elapsed() < Duration::from_secs(6));
                if let (Some(n), Some(View::Dm(p))) = (&self.node, self.view) {
                    self.path = n.path_info(&p);
                }
                if let Some(n) = &self.node {
                    let code = n.my_code();
                    if code != self.my_code {
                        self.my_code = code;
                    }
                }
                party
            }
            Msg::Window(e) => {
                match e {
                    window::Event::Focused => {
                        self.focused = true;
                        match (&self.node, self.view) {
                            (Some(n), Some(View::Dm(p))) => n.mark_read(&p),
                            (Some(n), Some(View::Channel(g, c))) => {
                                n.mark_channel_read(&g, &c);
                                self.gunread.insert(g, n.guild_unread(&g));
                            }
                            _ => {}
                        }
                    }
                    window::Event::Unfocused => self.focused = false,
                    window::Event::FileHovered(_) => self.dragging = true,
                    window::Event::FilesHoveredLeft => self.dragging = false,
                    window::Event::FileDropped(p) => {
                        self.dragging = false;
                        return self.update(Msg::Picked(vec![p]));
                    }
                    window::Event::CloseRequested => return self.close_requested(),
                    _ => {}
                }
                Task::none()
            }
            Msg::Shot(s) => {
                if let Ok(path) = std::env::var("CARILLON_SCREENSHOT")
                    && let Some(img) = ::image::RgbaImage::from_raw(s.size.width, s.size.height, s.rgba.to_vec())
                {
                    let _ = img.save(&path);
                    println!("screenshot: {path}");
                }
                if std::env::var("CARILLON_EXIT_AFTER_SHOT").is_ok() {
                    return self.quit();
                }
                Task::none()
            }

            Msg::Open(v) => self.open_view(v),
            Msg::AddCode(s) => {
                self.add_code = s;
                self.add_status = None;
                Task::none()
            }
            Msg::PasteCode => iced::clipboard::read().map(Msg::Pasted),
            Msg::Pasted(s) => {
                if let Some(s) = s {
                    self.add_code = s.trim().to_string();
                    self.add_status = None;
                }
                Task::none()
            }
            Msg::AddFriend => {
                let Some(n) = &self.node else { return Task::none() };
                self.add_status = Some(match n.add_friend(&self.add_code) {
                    Ok(msg) => {
                        self.add_code.clear();
                        Ok(msg)
                    }
                    Err(e) => Err(format!("{e:#}")),
                });
                self.reload_friends();
                Task::none()
            }
            Msg::Accept(id) => {
                if let Some(n) = &self.node
                    && let Err(e) = n.accept_friend(&id)
                {
                    self.toast(format!("{e:#}"));
                }
                self.reload_friends();
                Task::none()
            }
            Msg::AskRemove(id) => {
                self.modal = Some(Modal::ConfirmRemove(id));
                Task::none()
            }
            Msg::Remove(id) => {
                self.modal = None;
                if let Some(n) = &self.node
                    && let Err(e) = n.remove_friend(&id)
                {
                    self.toast(format!("{e:#}"));
                }
                if self.view == Some(View::Dm(id)) {
                    self.view = Some(View::Friends(Tab::All));
                }
                self.reload_friends();
                Task::none()
            }
            Msg::CopyCode => {
                self.toast("Código copiado. Mande para quem você quer adicionar.");
                iced::clipboard::write(self.my_code.clone())
            }

            Msg::Composer(s) => {
                if let Some(n) = &self.node
                    && !s.is_empty()
                {
                    match self.view {
                        Some(View::Dm(p)) => n.typing(&p),
                        Some(View::Channel(g, c)) if self.editing.is_none() => n.guild_typing(&g, &c),
                        _ => {}
                    }
                }
                self.composer = s;
                Task::none()
            }
            Msg::Send => {
                self.fun.open = None;
                // :atalhos: completos viram emoji
                if self.composer.contains(':') {
                    self.composer = fun_ui::expand_shortcodes(&self.composer);
                }
                // Enter com sugestão de :atalho aberta escolhe a primeira
                if let Some(e) = fun_ui::shortcode_suggestions(&self.composer).first() {
                    return self.update_fun(fun_ui::FMsg::Shortcode(e.as_str().to_string()));
                }
                // só um link de GIF: manda o GIF (como arquivo), não o link
                if self.attachments.is_empty() && fun_ui::gif_link(self.composer.trim()) {
                    let url = self.composer.trim().to_string();
                    self.composer.clear();
                    let lib = self.node.as_ref().map(|n| n.data_dir().join("gifs"));
                    return Task::future(async move {
                        match fun_ui::fetch_gif(url.clone(), lib).await {
                            Ok(Some(p)) => Msg::Fun(fun_ui::FMsg::SendFile(p)),
                            Ok(None) => Msg::Fun(fun_ui::FMsg::LinkFailed(url, "esse link não tem um GIF".into())),
                            Err(e) => Msg::Fun(fun_ui::FMsg::LinkFailed(url, e)),
                        }
                    });
                }
                // GIFs enviados entram na sua coleção (botão GIF)
                for a in &self.attachments {
                    if fun_ui::is_gif(&a.name) {
                        self.save_gif(&a.path);
                    }
                }
                if let (Some(n), Some(View::Channel(g, ch))) = (self.node.clone(), self.view) {
                    if let Some(id) = self.editing {
                        match n.guild_edit(&g, &id, &self.composer) {
                            Ok(()) => {
                                self.editing = None;
                                self.composer.clear();
                            }
                            Err(e) => self.toast(format!("{e:#}")),
                        }
                        return Task::none();
                    }
                    if !self.attachments.is_empty() {
                        let files: Vec<PathBuf> = self.attachments.drain(..).map(|a| a.path).collect();
                        let caption = std::mem::take(&mut self.composer);
                        return Task::future(async move {
                            for (i, path) in files.into_iter().enumerate() {
                                let cap = if i == 0 { caption.as_str() } else { "" };
                                n.guild_send_file(&g, &ch, path, cap).await.map_err(|e| format!("{e:#}"))?;
                            }
                            Ok(())
                        })
                        .map(Msg::Sent);
                    }
                    if self.composer.trim().is_empty() {
                        return Task::none();
                    }
                    match n.guild_send(&g, &ch, &self.composer, self.x.replying) {
                        Ok(_) => {
                            self.composer.clear();
                            self.x.replying = None;
                        }
                        Err(e) => self.toast(format!("{e:#}")),
                    }
                    return Task::none();
                }
                let (Some(n), Some(View::Dm(p))) = (self.node.clone(), self.view) else { return Task::none() };
                if !self.attachments.is_empty() {
                    // Arquivos em ordem; o texto vira legenda do primeiro.
                    let files: Vec<PathBuf> = self.attachments.drain(..).map(|a| a.path).collect();
                    let caption = std::mem::take(&mut self.composer);
                    return Task::future(async move {
                        for (i, path) in files.into_iter().enumerate() {
                            let cap = if i == 0 { caption.as_str() } else { "" };
                            n.send_file(&p, path, cap).await.map_err(|e| format!("{e:#}"))?;
                        }
                        Ok(())
                    })
                    .map(Msg::Sent);
                }
                if self.composer.trim().is_empty() {
                    return Task::none();
                }
                let sent = match self.x.replying {
                    Some(r) => n.send_reply(&p, &self.composer, r),
                    None => n.send_text(&p, &self.composer),
                };
                match sent {
                    Ok(_) => {
                        self.composer.clear();
                        self.x.replying = None;
                    }
                    Err(e) => self.toast(format!("{e:#}")),
                }
                Task::none()
            }
            Msg::PasteKey => {
                let (Some(n), Some(View::Dm(_) | View::Channel(..))) = (&self.node, self.view) else { return Task::none() };
                if self.modal.is_some() {
                    return Task::none();
                }
                let dir = n.data_dir().join("enviados");
                Task::future(async move {
                    tokio::task::spawn_blocking(move || read_clipboard(&dir))
                        .await
                        .unwrap_or_else(|e| Clip::Error(e.to_string()))
                })
                .map(Msg::Clipboard)
            }
            Msg::Clipboard(c) => {
                match c {
                    Clip::Files(paths) => {
                        // Gerenciadores de arquivo também põem o caminho como texto:
                        // tira o que a caixa de texto colou junto.
                        for p in &paths {
                            let s = p.to_string_lossy();
                            for v in [format!("file://{s}"), s.to_string()] {
                                if let Some(i) = self.composer.rfind(&v) {
                                    self.composer.replace_range(i..i + v.len(), "");
                                }
                            }
                        }
                        self.composer = self.composer.trim_end().to_string();
                        self.add_attachments(paths);
                    }
                    Clip::Image(path) => self.add_attachments(vec![path]),
                    Clip::ImageFrom(png, src) => {
                        // tenta o original (GIF animado); se não for GIF, fica o PNG
                        let lib = self.node.as_ref().map(|n| n.data_dir().join("gifs"));
                        return Task::future(async move {
                            match fun_ui::fetch_gif(src, lib).await {
                                Ok(Some(gif)) => {
                                    let _ = std::fs::remove_file(&png);
                                    Msg::Fun(fun_ui::FMsg::Attach(gif, None))
                                }
                                _ => Msg::Fun(fun_ui::FMsg::Attach(png, None)),
                            }
                        });
                    }
                    Clip::HtmlImg(src) => {
                        let lib = self.node.as_ref().map(|n| n.data_dir().join("gifs"));
                        return Task::future(async move {
                            match fun_ui::fetch_gif(src, lib).await {
                                Ok(Some(gif)) => Msg::Fun(fun_ui::FMsg::Attach(gif, None)),
                                _ => Msg::Fun(fun_ui::FMsg::Nothing),
                            }
                        });
                    }
                    Clip::GifLink(url) => {
                        let lib = self.node.as_ref().map(|n| n.data_dir().join("gifs"));
                        self.toast("Baixando o GIF…");
                        return Task::future(async move {
                            let r = fun_ui::fetch_gif(url.clone(), lib).await;
                            Msg::Fun(fun_ui::FMsg::Attach(
                                match r {
                                    Ok(Some(p)) => p,
                                    Ok(None) => return Msg::Fun(fun_ui::FMsg::LinkFailed(url, "esse link não tem um GIF".into())),
                                    Err(e) => return Msg::Fun(fun_ui::FMsg::LinkFailed(url, e)),
                                },
                                Some(url),
                            ))
                        });
                    }
                    Clip::Nothing => {}
                    Clip::Error(e) => self.toast(format!("Não consegui ler a área de transferência: {e}")),
                }
                operation::focus(COMPOSER)
            }
            Msg::RemoveAttachment(i) => {
                if i < self.attachments.len() {
                    let a = self.attachments.remove(i);
                    if a.temporary {
                        let _ = std::fs::remove_file(&a.path);
                    }
                }
                Task::none()
            }
            Msg::Escape => {
                if self.fun.open.is_some() {
                    self.fun.open = None;
                    return iced::widget::operation::focus(COMPOSER);
                }
                if let Some(t) = self.screen_escape() {
                    return t;
                }
                if self.sc.choosing {
                    self.sc.choosing = false;
                    return Task::none();
                }
                if self.pt.choosing {
                    self.pt.choosing = false;
                    return Task::none();
                }
                if self.modal.is_some() {
                    return self.update(Msg::CloseModal);
                }
                if self.editing.take().is_some() {
                    self.composer.clear();
                }
                if self.x.menu.take().is_some() || self.x.viewer.take().is_some() || self.x.replying.take().is_some() {
                    return Task::none();
                }
                self.guild_menu = false;
                while let Some(a) = self.attachments.pop() {
                    if a.temporary {
                        let _ = std::fs::remove_file(&a.path);
                    }
                }
                Task::none()
            }
            Msg::Attach => Task::future(async {
                rfd::AsyncFileDialog::new()
                    .set_title("Enviar arquivos")
                    .pick_files()
                    .await
                    .map(|v| v.into_iter().map(|f| f.path().to_path_buf()).collect())
                    .unwrap_or_default()
            })
            .map(Msg::Picked),
            Msg::Picked(paths) => {
                if !matches!(self.view, Some(View::Dm(_) | View::Channel(..))) {
                    if !paths.is_empty() {
                        self.toast("Abra uma conversa para enviar arquivos.");
                    }
                    return Task::none();
                }
                self.add_attachments(paths);
                operation::focus(COMPOSER)
            }
            Msg::Sent(r) => {
                if let Err(e) = r {
                    self.toast(e);
                }
                Task::none()
            }
            Msg::Hover(id) => {
                self.hovered = id;
                self.update_extras(msg_ui::XMsg::Hovered(id))
            }
            Msg::Unhover(id) => {
                if self.hovered == Some(id) {
                    self.hovered = None;
                }
                Task::none()
            }
            Msg::Delete(id) => {
                if let Some(n) = &self.node {
                    let res = match self.view {
                        Some(View::Channel(g, _)) => n.guild_delete(&g, &id),
                        _ => n.delete_message(&id),
                    };
                    if let Err(e) = res {
                        self.toast(format!("{e:#}"));
                    }
                }
                Task::none()
            }
            Msg::CopyText(s) => {
                self.toast("Mensagem copiada");
                iced::clipboard::write(s)
            }
            Msg::SaveFile(id) => {
                if let Some(n) = &self.node
                    && let Err(e) = n.save_file(&id)
                {
                    self.toast(format!("{e:#}"));
                }
                Task::none()
            }
            Msg::OpenPath(p) => {
                let _ = opener::open(&p);
                Task::none()
            }
            Msg::Reveal(p) => {
                let _ = opener::reveal(&p);
                Task::none()
            }

            Msg::OpenSettings => {
                self.modal = Some(Modal::Settings(self.draft()));
                Task::none()
            }
            Msg::CloseModal => {
                if let Some(Modal::Account(_)) = self.modal {
                    return Task::none();
                }
                self.modal = None;
                Task::none()
            }
            Msg::DraftNick(s) => {
                if let Some(Modal::Settings(d)) = &mut self.modal {
                    d.nick = s.chars().take(32).collect();
                    d.error = None;
                }
                Task::none()
            }
            Msg::DraftRelay(v) => {
                if let Some(Modal::Settings(d)) = &mut self.modal {
                    d.no_relay = v;
                    if v {
                        d.hide_ip = false;
                    }
                }
                Task::none()
            }
            Msg::DraftHideIp(v) => {
                if let Some(Modal::Settings(d)) = &mut self.modal {
                    d.hide_ip = v;
                    if v {
                        d.no_relay = false;
                    }
                }
                Task::none()
            }
            Msg::DraftUpnp(v) => {
                if let Some(Modal::Settings(d)) = &mut self.modal {
                    d.upnp = v;
                }
                Task::none()
            }
            Msg::PickAvatar => Task::future(async {
                rfd::AsyncFileDialog::new()
                    .set_title("Escolher foto")
                    .add_filter("Imagens", &["png", "jpg", "jpeg", "webp", "gif", "bmp"])
                    .pick_file()
                    .await
                    .map(|f| f.path().to_path_buf())
            })
            .map(Msg::AvatarPicked),
            Msg::AvatarPicked(p) => {
                let Some(p) = p else { return Task::none() };
                // GIF animado leva um tempo para reduzir: fora da tela
                Task::future(async move {
                    let r = tokio::task::spawn_blocking(move || carillon_core::make_avatar(&p).map_err(|e| format!("{e:#}"))).await;
                    Msg::AvatarMade(r.unwrap_or_else(|e| Err(e.to_string())))
                })
            }
            Msg::AvatarMade(res) => {
                match &mut self.modal {
                    Some(Modal::Settings(d)) => match res {
                        Ok(bytes) => {
                            d.avatar_handle = Some(image::Handle::from_bytes(bytes.clone()));
                            d.avatar = Some(bytes);
                        }
                        Err(e) => d.error = Some(format!("Não consegui abrir a imagem: {e}")),
                    },
                    Some(Modal::Account(f)) => match res {
                        Ok(bytes) => {
                            f.avatar_handle = Some(image::Handle::from_bytes(bytes.clone()));
                            f.avatar = Some(bytes);
                        }
                        Err(e) => f.error = Some(format!("Não consegui abrir a imagem: {e}")),
                    },
                    _ => {}
                }
                Task::none()
            }
            Msg::Acct(m) => {
                let (Some(n), Some(Modal::Account(f))) = (self.node.clone(), &mut self.modal) else {
                    return Task::none();
                };
                match f.update(m, &n) {
                    account::Outcome::Stay(t) => t,
                    account::Outcome::Done(msg) => {
                        self.modal = None;
                        self.reload_friends();
                        self.toast(msg);
                        Task::none()
                    }
                    account::Outcome::Relaunch => self.relaunch(),
                }
            }
            Msg::SecOpen(s) => {
                if let Some(Modal::Settings(d)) = &mut self.modal {
                    d.sec = s;
                    d.sec_msg = None;
                    d.pw1.clear();
                    d.pw2.clear();
                    d.phrase.clear();
                }
                Task::none()
            }
            Msg::SecPw1(s) => {
                if let Some(Modal::Settings(d)) = &mut self.modal {
                    d.pw1 = s;
                    d.sec_msg = None;
                }
                Task::none()
            }
            Msg::SecPw2(s) => {
                if let Some(Modal::Settings(d)) = &mut self.modal {
                    d.pw2 = s;
                    d.sec_msg = None;
                }
                Task::none()
            }
            Msg::SecPhrase(s) => {
                if let Some(Modal::Settings(d)) = &mut self.modal {
                    d.phrase = s;
                    d.sec_msg = None;
                }
                Task::none()
            }
            Msg::SecExport => {
                let Some(Modal::Settings(d)) = &mut self.modal else { return Task::none() };
                if let Err(e) = carillon_core::backup::check_password(&d.pw1) {
                    d.sec_msg = Some(Err(format!("Senha fraca: {e}.")));
                    return Task::none();
                }
                if d.pw1 != d.pw2 {
                    d.sec_msg = Some(Err("As senhas não batem.".into()));
                    return Task::none();
                }
                let name = chrono::Local::now().format("carillon-%Y-%m-%d.carillon").to_string();
                Task::future(async move {
                    rfd::AsyncFileDialog::new()
                        .set_title("Salvar backup do Carillon")
                        .set_file_name(name)
                        .add_filter("Backup do Carillon", &["carillon"])
                        .save_file()
                        .await
                        .map(|f| f.path().to_path_buf())
                })
                .map(Msg::SecExportTo)
            }
            Msg::SecExportTo(p) => {
                let (Some(p), Some(n), Some(Modal::Settings(d))) = (p, self.node.clone(), &mut self.modal) else {
                    return Task::none();
                };
                let p = if p.extension().is_none() { p.with_extension("carillon") } else { p };
                d.busy = true;
                let pw = d.pw1.clone();
                Task::future(async move {
                    n.export_backup(&p, &pw)
                        .await
                        .map(|_| format!("Backup salvo em {}. Guarde o arquivo e a senha em lugares diferentes.", p.display()))
                        .map_err(|e| format!("{e:#}"))
                })
                .map(Msg::SecDone)
            }
            Msg::SecRevoke => {
                let (Some(n), Some(Modal::Settings(d))) = (self.node.clone(), &mut self.modal) else {
                    return Task::none();
                };
                d.sec_msg = Some(
                    n.revoke_other_devices(&d.phrase)
                        .map(|_| "Pronto: só este aparelho vale agora. Os outros param de conectar assim que seus amigos receberem o aviso.".to_string())
                        .map_err(|e| format!("{e:#}")),
                );
                if matches!(d.sec_msg, Some(Ok(_))) {
                    d.phrase.clear();
                    d.sec = None;
                }
                Task::none()
            }
            Msg::SecDone(r) => {
                if let Some(Modal::Settings(d)) = &mut self.modal {
                    d.busy = false;
                    if r.is_ok() {
                        d.sec = None;
                        d.pw1.clear();
                        d.pw2.clear();
                    }
                    d.sec_msg = Some(r);
                }
                Task::none()
            }
            Msg::SaveDraft => {
                let Some(n) = self.node.clone() else { return Task::none() };
                let Some(Modal::Settings(d)) = &mut self.modal else {
                    return Task::none();
                };
                if let Err(e) = n.set_profile(&d.nick, d.avatar.clone()) {
                    d.error = Some(format!("{e:#}"));
                    return Task::none();
                }
                let close = match d.close_action.as_str() {
                    x if x == CLOSE_OPTS[1] => Some("tray"),
                    x if x == CLOSE_OPTS[2] => Some("quit"),
                    _ => None,
                };
                let _ = n.set_setting("close.action", close);
                if d.autostart != autostart::enabled()
                    && let Err(e) = autostart::set(d.autostart)
                {
                    d.error = Some(format!("Iniciar com o sistema: {e}"));
                    return Task::none();
                }
                let dev = |s: &str| (s != DEFAULT_DEV).then(|| s.to_string());
                let devices_changed = n.setting("voice.in").filter(|s| !s.is_empty()) != dev(&d.voice_in)
                    || n.setting("voice.out").filter(|s| !s.is_empty()) != dev(&d.voice_out);
                let _ = n.set_setting("voice.in", dev(&d.voice_in).as_deref());
                let _ = n.set_setting("voice.out", dev(&d.voice_out).as_deref());
                let _ = n.set_setting("camera.dev", dev(&d.camera).as_deref());
                let _ = n.set_flag("voice.noise", d.noise);
                let _ = n.set_flag("voice.echo", d.echo);
                if let Some(e) = &self.vc.engine {
                    e.set_capture(carillon_voice::CaptureOpts { noise_suppression: d.noise, echo_cancel: d.echo, ..Default::default() });
                }
                let relay_changed = d.no_relay != n.no_relay() || d.hide_ip != n.hide_ip() || d.upnp != n.upnp();
                if relay_changed {
                    let _ = n.set_no_relay(d.no_relay);
                    let _ = n.set_hide_ip(d.hide_ip);
                    let _ = n.set_upnp(d.upnp);
                }
                self.modal = None;
                self.reload_friends();
                if devices_changed {
                    self.apply_voice_devices();
                }
                if relay_changed {
                    self.toast("Modo de rede salvo. Feche e abra o Carillon para aplicar.");
                }
                Task::none()
            }
            Msg::DismissToast(id) => {
                self.toasts.retain(|t| t.id != id);
                Task::none()
            }
        }
    }

    fn on_event(&mut self, e: Event) -> Task<Msg> {
        match e {
            Event::Network { relay } => self.relay = Some(relay),
            Event::FriendsChanged => {
                self.reload_friends();
                if let Some(View::Dm(p)) = self.view
                    && self.friend(&p).is_none()
                {
                    self.view = Some(View::Friends(Tab::All));
                }
            }
            Event::Presence { peer, online } => {
                if online {
                    self.online.insert(peer);
                } else {
                    self.online.remove(&peer);
                    self.typing.remove(&peer);
                }
                if self.view == Some(View::Dm(peer))
                    && let Some(n) = &self.node
                {
                    self.path = n.path_info(&peer);
                }
                self.reload_friends();
            }
            Event::Message { peer, id, new } => {
                let viewing = self.view == Some(View::Dm(peer));
                if new
                    && let Some(n) = &self.node
                    && let Some(m) = n.message(&id)
                    && !m.outgoing
                {
                    self.typing.remove(&peer);
                    if viewing && self.focused {
                        n.mark_read(&peer);
                    } else {
                        let nick = self.friend(&peer).map(|f| f.nick.clone()).unwrap_or_default();
                        let body = if m.body.is_empty() {
                            m.file.as_ref().map(|f| format!("📎 {}", f.name)).unwrap_or_default()
                        } else {
                            m.body.clone()
                        };
                        notify(&nick, &body);
                    }
                }
                if viewing {
                    self.reload_messages();
                    self.progress.remove(&id);
                    if new {
                        return to_bottom();
                    }
                }
            }
            Event::Typing { peer } => {
                self.typing.insert(peer, Instant::now());
            }
            Event::FileProgress { id, done, total } => {
                self.progress.insert(id, (done, total));
            }
            Event::FileSaved { id, path } => {
                self.progress.remove(&id);
                let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                self.toast(format!("Salvo em Downloads/Carillon: {name}"));
                let _ = opener::reveal(&path);
            }
            Event::Notice(s) => self.toast(s),
            Event::Security(s) => self.alert(s),
            Event::Account => self.reload_friends(),
            e @ (Event::Voice | Event::CallDeclined { .. }) => return self.on_voice_event(e),
            e @ Event::Screen => return self.on_screen_event(e),
            e @ Event::Party => return self.on_party_event(e),
            e @ (Event::Guild { .. }
            | Event::GuildMessage { .. }
            | Event::GuildTyping { .. }
            | Event::Joined(_)
            | Event::GuildGone { .. }) => return self.on_guild_event(e),
            Event::GuildPreview(_) => self.refresh_invites(),
            Event::History { peer, count } => {
                if count > 0 {
                    let nick = self.friend(&peer).map(|f| f.nick.clone()).unwrap_or_default();
                    self.toast(format!("{count} mensagens recuperadas da conversa com {nick}"));
                }
                if self.view == Some(View::Dm(peer)) {
                    self.reload_messages();
                    return to_bottom();
                }
            }
        }
        Task::none()
    }

    // ------------------------------------------------------------ view

    fn view(&self) -> Element<'_, Msg> {
        if self.node.is_none() {
            return self.splash();
        }
        if self.sc.fullscreen
            && let Some(st) = self.stage().or_else(|| self.party_stage())
        {
            return st;
        }
        let body = row![self.rail(), self.sidebar(), self.main()].height(Length::Fill);
        let mut layers = stack![body].width(Length::Fill).height(Length::Fill);
        let drop_target = match self.view {
            Some(View::Dm(p)) => Some((
                format!("Solte para enviar a {}", self.friend(&p).map(|f| f.nick.as_str()).unwrap_or("")),
                "Os arquivos vão direto do seu PC para o dele.",
            )),
            Some(View::Channel(g, c)) => self.state(&g).and_then(|s| s.channels.iter().find(|x| x.id == c)).map(|c| {
                (format!("Solte para enviar em #{}", c.name), "Quem quiser baixa direto de você (ou de quem já baixou).")
            }),
            _ => None,
        };
        if self.dragging
            && let Some((title, sub)) = drop_target
        {
            layers = layers.push(
                container(
                    container(
                        column![
                            icon(&ICONS.paperclip, 40.0, ACCENT),
                            text(title).size(20).font(SEMIBOLD),
                            text(sub).size(13).color(MUTED),
                        ]
                        .spacing(10)
                        .align_x(Alignment::Center),
                    )
                    .padding(36)
                    .style(modal_card),
                )
                .center(Length::Fill)
                .style(backdrop),
            );
        }
        if let Some(m) = &self.modal {
            layers = layers.push(self.modal_view(m));
        }
        if let Some(c) = self.incoming_call() {
            layers = layers.push(c);
        }
        if let Some(c) = self.volume_card() {
            layers = layers.push(c);
        }
        if let Some(c) = self.party_card() {
            layers = layers.push(c);
        }
        if let Some(c) = self.share_card() {
            layers = layers.push(c);
        }
        if let Some(c) = self.image_viewer() {
            layers = layers.push(c);
        }
        if let Some(c) = self.context_menu() {
            layers = layers.push(c);
        }
        if !self.toasts.is_empty() {
            layers = layers.push(self.toasts_view());
        }
        layers.into()
    }

    fn splash(&self) -> Element<'_, Msg> {
        let inner: Element<_> = match &self.boot_error {
            Some(e) => column![
                ui::logo(88.0),
                text("Não deu para iniciar o Carillon").size(22).font(SEMIBOLD),
                text(e.clone()).size(13).color(MUTED),
            ]
            .spacing(14)
            .align_x(Alignment::Center)
            .into(),
            None => column![
                ui::logo(96.0),
                text("Carillon").size(28).font(BOLD).color(ACCENT2),
                text("Preparando sua conexão…").size(14).color(MUTED),
            ]
            .spacing(12)
            .align_x(Alignment::Center)
            .into(),
        };
        center(inner).style(bg(MAIN)).into()
    }

    fn rail(&self) -> Element<'_, Msg> {
        let home = tooltip(
            button(center(ui::logo(30.0)).width(48).height(48))
                .padding(0)
                .style(btn_rail(!matches!(self.view, Some(View::Channel(..)))))
                .on_press(Msg::Open(View::Friends(Tab::Online))),
            container(text("Mensagens diretas").size(13)).padding([6, 10]).style(toast),
            tooltip::Position::Right,
        );
        let add_server = tooltip(
            button(center(icon(&ICONS.plus, 22.0, GOOD)).width(48).height(48))
                .padding(0)
                .style(btn_rail(false))
                .on_press(Msg::G(guild_ui::GMsg::OpenAdd)),
            container(text("Fundar ou entrar numa guilda").size(13)).padding([6, 10]).style(toast),
            tooltip::Position::Right,
        );
        container(
            scrollable(
                column![
                    home,
                    container(space().height(2)).width(32).style(bg(LINE2)),
                    self.rail_guilds(),
                    add_server
                ]
                .spacing(10)
                .align_x(Alignment::Center),
            )
            .direction(scrollable::Direction::Vertical(scrollable::Scrollbar::new().width(0).scroller_width(0))),
        )
        .padding([12, 12])
        .height(Length::Fill)
        .style(bg(RAIL))
        .into()
    }

    fn sidebar(&self) -> Element<'_, Msg> {
        let friends_active = matches!(self.view, Some(View::Friends(_)));
        let pending = self.friends.iter().filter(|f| f.state == FriendState::Incoming).count();
        let mut friends_btn = row![
            icon(&ICONS.users, 18.0, if friends_active { TEXT } else { MUTED }),
            text("Amigos").size(15).font(MEDIUM)
        ]
        .spacing(12)
        .align_y(Alignment::Center);
        if pending > 0 {
            friends_btn = friends_btn.push(space::horizontal()).push(
                container(text(pending.to_string()).size(11).font(BOLD)).padding([1, 7]).style(badge(BAD)),
            );
        }
        let header = column![
            button(friends_btn.width(Length::Fill))
                .width(Length::Fill)
                .padding([9, 10])
                .style(btn_item(friends_active))
                .on_press(Msg::Open(View::Friends(Tab::Online))),
        ]
        .padding([10, 8]);

        let mut dms = Column::new().spacing(2).padding([0, 8]);
        for f in self.friends.iter().filter(|f| f.state == FriendState::Friend) {
            let active = self.view == Some(View::Dm(f.id));
            let online = self.online.contains(&f.id);
            let typing = self.typing.contains_key(&f.id);
            let sub: Element<_> = if typing {
                text("digitando…").size(12).color(ACCENT).into()
            } else if online {
                text("online").size(12).color(MUTED).into()
            } else {
                text(ui::fmt_last_seen(f.last_seen)).size(12).color(FAINT).into()
            };
            let mut r = row![
                avatar_presence(self.avatars.get(&f.id).map(|a| &a.1), &f.nick, &f.id, 34.0, online, SIDEBAR),
                column![
                    text(f.nick.clone())
                        .size(15)
                        .font(if f.unread > 0 { SEMIBOLD } else { MEDIUM })
                        .color(if f.unread > 0 || active { TEXT } else { MUTED })
                        .wrapping(text::Wrapping::None),
                    sub
                ]
                .spacing(1)
                .width(Length::Fill),
            ]
            .spacing(11)
            .align_y(Alignment::Center);
            if f.unread > 0 {
                r = r.push(
                    container(text(f.unread.min(99).to_string()).size(11).font(BOLD))
                        .padding([1, 7])
                        .style(badge(BAD)),
                );
            }
            dms = dms.push(
                button(r)
                    .width(Length::Fill)
                    .padding([6, 8])
                    .style(btn_item(active))
                    .on_press(Msg::Open(View::Dm(f.id))),
            );
        }
        let list = scrollable(column![
            container(text("MENSAGENS DIRETAS").size(11).font(SEMIBOLD).color(FAINT)).padding([6, 18]),
            dms,
        ])
        .style(scroll)
        .height(Length::Fill);

        let (header, list): (Element<_>, Element<_>) = match self.view {
            Some(View::Channel(g, c)) => self.guild_sidebar(g, c),
            _ => (header.into(), list.into()),
        };

        // painel do usuário
        let net = match (self.relay, self.node.as_ref().is_some_and(|n| n.no_relay())) {
            (_, true) => ("Modo privado", WARN),
            (Some(true), _) => ("Conectado", GOOD),
            (Some(false), _) => ("Sem relay: só direto", WARN),
            (None, _) => ("Conectando…", MUTED),
        };
        let me_av: Element<_> = match self.node.as_ref().map(|n| n.user_id().unwrap_or(n.id())) {
            Some(id) => avatar_presence(self.me_avatar.as_ref(), &self.me_nick, &id, 36.0, true, USER_PANEL),
            None => space().into(),
        };
        let user = container(
            row![
                me_av,
                column![
                    text(self.me_nick.clone()).size(14).font(SEMIBOLD).wrapping(text::Wrapping::None),
                    text(net.0).size(12).color(net.1),
                ]
                .spacing(1)
                .width(Length::Fill),
                self.mute_buttons(),
                tooltip(
                    button(icon(&ICONS.settings, 18.0, MUTED)).padding(7).style(btn_ghost).on_press(Msg::OpenSettings),
                    container(text("Configurações").size(12)).padding([5, 9]).style(toast),
                    tooltip::Position::Top,
                ),
            ]
            .spacing(2)
            .align_y(Alignment::Center),
        )
        .padding([10, 10])
        .style(bg(USER_PANEL));
        let user: Element<_> = match self.voice_panel() {
            Some(p) => {
                let mut c = column![];
                if let Some(pv) = self.share_preview() {
                    c = c.push(pv);
                }
                c.push(p).push(container(space().height(1)).width(Length::Fill).style(bg(LINE))).push(user).into()
            }
            None => user.into(),
        };

        let mut side = column![header, list];
        if let Some(b) = self.update_banner() {
            side = side.push(container(b).padding([8, 8]));
        }
        container(side.push(user))
            .width(272)
            .height(Length::Fill)
            .style(bg(SIDEBAR))
            .into()
    }

    /// Aviso de atualização no rodapé da barra lateral.
    fn update_banner(&self) -> Option<Element<'_, Msg>> {
        let (title, sub, action): (String, String, Option<(&str, Msg)>) = match self.upd.as_ref()? {
            update::State::Available(m) => (
                format!("Carillon {} disponível", m.version),
                if update::packaged() {
                    format!("Você está na {}. Atualize pelo gerenciador de pacotes.", update::CURRENT)
                } else {
                    format!("Você está na {}", update::CURRENT)
                },
                Some((if update::packaged() { "Ver" } else { "Atualizar" }, Msg::UpdInstall)),
            ),
            update::State::Downloading { version, done, total } => (
                format!("Baixando Carillon {version}"),
                if *total > 0 {
                    format!("{}%  ·  {:.1} de {:.1} MB", done * 100 / total, *done as f64 / 1e6, *total as f64 / 1e6)
                } else {
                    "conectando…".into()
                },
                None,
            ),
            update::State::Ready(v) => (
                format!("Carillon {v} pronto"),
                "Reabra para aplicar".into(),
                Some(("Reiniciar", Msg::UpdRestart)),
            ),
            _ => return None,
        };
        let mut r = row![
            icon(&ICONS.download, 18.0, ACCENT),
            column![
                text(title).size(13).font(SEMIBOLD).wrapping(text::Wrapping::None),
                text(sub).size(11).color(MUTED).wrapping(text::Wrapping::None),
            ]
            .spacing(1)
            .width(Length::Fill),
        ]
        .spacing(10)
        .align_y(Alignment::Center);
        if let Some((label, msg)) = action {
            r = r.push(button(text(label).size(12).font(SEMIBOLD)).padding([6, 10]).style(btn_primary).on_press(msg));
        }
        Some(container(r).padding([10, 12]).width(Length::Fill).style(update_card).into())
    }

    fn main(&self) -> Element<'_, Msg> {
        if let Some(st) = self.stage() {
            return container(st).width(Length::Fill).height(Length::Fill).style(bg(MAIN)).into();
        }
        // atividade (vídeo/música): no topo com o chat/sala embaixo, ou expandida
        let video = self.party_stage();
        let music = if video.is_none() { self.music_view() } else { None };
        let docked = match (video, music) {
            (Some(v), _) => Some((v, true)),
            (None, Some(m)) => Some((m, false)),
            _ => None,
        };
        let docked = match docked {
            Some((d, _)) if self.pt.expanded => return container(d).width(Length::Fill).height(Length::Fill).style(bg(MAIN)).into(),
            d => d,
        };
        let base = self.main_base();
        match docked {
            Some((d, is_video)) => {
                let top = container(d).width(Length::Fill).style(bg(MAIN));
                let top = if is_video { top.height(Length::FillPortion(3)) } else { top };
                column![top, container(space()).width(Length::Fill).height(1).style(bg(LINE2)), container(base).width(Length::Fill).height(Length::FillPortion(2))].into()
            }
            None => base,
        }
    }

    fn main_base(&self) -> Element<'_, Msg> {
        if self.sc.show_room
            && let Some(n) = &self.node
            && let Some(carillon_core::Room::Channel(g, c)) = n.voice_state().room
        {
            let name = self.state(&g).and_then(|s| s.channels.iter().find(|x| x.id == c).map(|x| x.name.clone())).unwrap_or_default();
            return container(self.voice_room_view(g, c, name)).width(Length::Fill).height(Length::Fill).style(bg(MAIN)).into();
        }
        let content = match self.view {
            Some(View::Dm(p)) => match self.friend(&p) {
                Some(f) => self.dm_view(f),
                None => self.friends_view(Tab::All),
            },
            Some(View::Friends(t)) => self.friends_view(t),
            Some(View::Channel(g, c)) => self.channel_view(g, c),
            None => space().into(),
        };
        container(content).width(Length::Fill).height(Length::Fill).style(bg(MAIN)).into()
    }

    // ---------- amigos

    fn friends_view(&self, tab: Tab) -> Element<'_, Msg> {
        let pending = self.friends.iter().filter(|f| f.state != FriendState::Friend).count();
        let tab_btn = |label: String, t: Tab| {
            button(text(label).size(14).font(MEDIUM))
                .padding([6, 12])
                .style(btn_tab(tab == t))
                .on_press(Msg::Open(View::Friends(t)))
        };
        let header = container(
            row![
                icon(&ICONS.users, 20.0, MUTED),
                text("Amigos").size(16).font(SEMIBOLD),
                container(space().width(1).height(22)).style(bg(LINE2)),
                tab_btn("Online".into(), Tab::Online),
                tab_btn("Todos".into(), Tab::All),
                tab_btn(
                    if pending > 0 { format!("Pendentes · {pending}") } else { "Pendentes".into() },
                    Tab::Pending
                ),
                space::horizontal(),
                button(
                    row![
                        icon(&ICONS.user_plus, 16.0, if tab == Tab::Add { ACCENT } else { ACCENT_INK }),
                        text("Adicionar amigo").size(14).font(SEMIBOLD)
                    ]
                    .spacing(8)
                    .align_y(Alignment::Center)
                )
                .padding([7, 14])
                .style(if tab == Tab::Add { btn_secondary } else { btn_primary })
                .on_press(Msg::Open(View::Friends(Tab::Add))),
            ]
            .spacing(12)
            .align_y(Alignment::Center),
        )
        .padding([12, 20])
        .style(header_bar);

        let body: Element<_> = match tab {
            Tab::Add => self.add_view(),
            _ => {
                let list: Vec<&Friend> = self
                    .friends
                    .iter()
                    .filter(|f| match tab {
                        Tab::Online => f.state == FriendState::Friend && self.online.contains(&f.id),
                        Tab::All => f.state == FriendState::Friend,
                        Tab::Pending => f.state != FriendState::Friend,
                        Tab::Add => false,
                    })
                    .collect();
                if list.is_empty() {
                    let (title, sub) = match tab {
                        Tab::Online => ("Ninguém online agora", "Quando um amigo abrir o Carillon, ele aparece aqui."),
                        Tab::Pending => ("Nenhum pedido pendente", "Pedidos de amizade enviados e recebidos aparecem aqui."),
                        _ => ("Você ainda não tem amigos aqui", "Troque códigos com alguém para começar a conversar."),
                    };
                    empty_state(title, sub, tab != Tab::Pending)
                } else {
                    let label = match tab {
                        Tab::Online => format!("ONLINE — {}", list.len()),
                        Tab::All => format!("TODOS OS AMIGOS — {}", list.len()),
                        _ => format!("PENDENTES — {}", list.len()),
                    };
                    let mut col = Column::new().spacing(2);
                    col = col.push(container(text(label).size(11).font(SEMIBOLD).color(FAINT)).padding([4, 12]));
                    for f in list {
                        col = col.push(self.friend_row(f));
                    }
                    scrollable(container(col).padding([16, 20])).style(scroll).height(Length::Fill).into()
                }
            }
        };
        column![header, body].into()
    }

    fn friend_row<'a>(&'a self, f: &'a Friend) -> Element<'a, Msg> {
        let online = self.online.contains(&f.id);
        let (status, color) = match f.state {
            FriendState::Incoming => ("Quer ser seu amigo".to_string(), ACCENT),
            FriendState::Outgoing => ("Pedido enviado · aguardando".to_string(), MUTED),
            FriendState::Friend if online => ("Online".to_string(), GOOD),
            FriendState::Friend => (ui::fmt_last_seen(f.last_seen), FAINT),
        };
        let round = |h: &iced::widget::svg::Handle, c, m: Msg, tip: &'static str| {
            tooltip(
                button(center(icon(h, 17.0, c)).width(36).height(36))
                    .padding(0)
                    .style(round_btn)
                    .on_press(m),
                container(text(tip).size(12)).padding([5, 9]).style(toast),
                tooltip::Position::Top,
            )
        };
        let actions: Element<_> = match f.state {
            FriendState::Incoming => row![
                round(&ICONS.check, GOOD, Msg::Accept(f.id), "Aceitar"),
                round(&ICONS.x, BAD, Msg::Remove(f.id), "Recusar"),
            ]
            .spacing(8)
            .into(),
            FriendState::Outgoing => round(&ICONS.x, MUTED, Msg::Remove(f.id), "Cancelar pedido").into(),
            FriendState::Friend => row![
                round(&ICONS.message, TEXT, Msg::Open(View::Dm(f.id)), "Mensagem"),
                round(&ICONS.trash, BAD, Msg::AskRemove(f.id), "Desfazer amizade"),
            ]
            .spacing(8)
            .into(),
        };
        let r = row![
            avatar_presence(self.avatars.get(&f.id).map(|a| &a.1), &f.nick, &f.id, 38.0, online, MAIN),
            column![
                text(f.nick.clone()).size(15).font(SEMIBOLD),
                text(status).size(12).color(color)
            ]
            .spacing(2)
            .width(Length::Fill),
            actions,
        ]
        .spacing(12)
        .align_y(Alignment::Center);
        let content = container(r).padding([10, 12]);
        if f.state == FriendState::Friend {
            button(content)
                .padding(0)
                .width(Length::Fill)
                .style(btn_item(false))
                .on_press(Msg::Open(View::Dm(f.id)))
                .into()
        } else {
            container(content).width(Length::Fill).into()
        }
    }

    fn add_view(&self) -> Element<'_, Msg> {
        let status: Element<_> = match &self.add_status {
            Some(Ok(s)) => text(s.clone()).size(13).color(GOOD).into(),
            Some(Err(s)) => text(s.clone()).size(13).color(BAD).into(),
            None => text("O código começa com CAR. Ele leva só o seu ID público e como te encontrar — nenhuma senha.")
                .size(13)
                .color(FAINT)
                .into(),
        };
        let input = text_input("Cole aqui o código do seu amigo (CAR…)", &self.add_code)
            .id(ADD_INPUT)
            .on_input(Msg::AddCode)
            .on_submit(Msg::AddFriend)
            .padding([12, 14])
            .size(14)
            .style(style::input);
        let send = button(text("Enviar pedido").size(14).font(SEMIBOLD))
            .padding([12, 18])
            .style(btn_primary)
            .on_press_maybe((!self.add_code.trim().is_empty()).then_some(Msg::AddFriend));
        let paste = tooltip(
            button(icon(&ICONS.copy, 18.0, MUTED)).padding(11).style(btn_secondary).on_press(Msg::PasteCode),
            container(text("Colar da área de transferência").size(12)).padding([5, 9]).style(toast),
            tooltip::Position::Top,
        );
        let add = container(
            column![
                text("Adicionar amigo").size(18).font(BOLD),
                text("Cole o código que seu amigo te mandou. Vocês conversam direto, de PC para PC.")
                    .size(14)
                    .color(MUTED),
                row![input, paste, send].spacing(8).align_y(Alignment::Center),
                status,
            ]
            .spacing(12),
        )
        .padding(22)
        .style(card);

        let mine = container(
            column![
                row![
                    text("Seu código").size(18).font(BOLD),
                    space::horizontal(),
                    button(
                        row![icon(&ICONS.copy, 16.0, ACCENT_INK), text("Copiar código").size(14).font(SEMIBOLD)]
                            .spacing(8)
                            .align_y(Alignment::Center)
                    )
                    .padding([9, 14])
                    .style(btn_primary)
                    .on_press(Msg::CopyCode),
                ]
                .align_y(Alignment::Center),
                text("Mande este código para quem você quer adicionar (WhatsApp, Discord, e-mail…).")
                    .size(14)
                    .color(MUTED),
                container(text(self.my_code.clone()).size(13).color(ACCENT2).wrapping(text::Wrapping::Glyph))
                    .padding([12, 14])
                    .width(Length::Fill)
                    .style(panel(CODE_BG, 10.0)),
                text("Seu ID nunca muda. Os endereços dentro do código podem mudar; se um amigo não conseguir te achar, mande o código de novo.")
                    .size(12)
                    .color(FAINT),
            ]
            .spacing(12),
        )
        .padding(22)
        .style(card);

        scrollable(container(column![add, mine].spacing(18).max_width(760)).padding([22, 24]))
            .style(scroll)
            .height(Length::Fill)
            .into()
    }

    // ---------- conversa

    fn dm_view<'a>(&'a self, f: &'a Friend) -> Element<'a, Msg> {
        let online = self.online.contains(&f.id);
        let path_chip: Element<_> = match (online, self.path) {
            (true, Some((true, rtt))) => container(text(format!("P2P direto · {} ms", rtt.as_millis())).size(12))
                .padding([3, 10])
                .style(chip(GOOD))
                .into(),
            (true, Some((false, rtt))) => container(text(format!("via relay · {} ms", rtt.as_millis())).size(12))
                .padding([3, 10])
                .style(chip(WARN))
                .into(),
            (true, None) => container(text("online").size(12)).padding([3, 10]).style(chip(GOOD)).into(),
            (false, _) => container(text(ui::fmt_last_seen(f.last_seen)).size(12))
                .padding([3, 10])
                .style(chip(MUTED))
                .into(),
        };
        let header = container(
            row![
                avatar_presence(self.avatars.get(&f.id).map(|a| &a.1), &f.nick, &f.id, 30.0, online, MAIN),
                text(f.nick.clone()).size(16).font(SEMIBOLD),
                path_chip,
                space::horizontal(),
                tooltip(
                    button(icon(&ICONS.phone, 20.0, if online { TEXT } else { FAINT }))
                        .padding(8)
                        .style(btn_ghost)
                        .on_press_maybe(online.then_some(Msg::V(voice_ui::VMsg::Call(f.id)))),
                    container(text(if online { "Chamada de voz" } else { "Chamada de voz (amigo offline)" }).size(12))
                        .padding([5, 9])
                        .style(toast),
                    tooltip::Position::Bottom,
                ),
                tooltip(
                    button(icon(&ICONS.trash, 19.0, FAINT)).padding(8).style(btn_ghost).on_press(Msg::AskRemove(f.id)),
                    container(text("Desfazer amizade").size(12)).padding([5, 9]).style(toast),
                    tooltip::Position::Bottom,
                ),
            ]
            .spacing(12)
            .align_y(Alignment::Center),
        )
        .padding([10, 18])
        .style(header_bar);

        // mensagens
        let mut col = Column::new();
        col = col.push(self.dm_intro(f));
        let mut prev: Option<&Message> = None;
        for m in &self.messages {
            let grouped =
                prev.is_some_and(|p| p.outgoing == m.outgoing && m.ts - p.ts < 5 * 60 * 1000 && !p.deleted && m.reply.is_none());
            col = col.push(self.message_view(f, m, grouped));
            prev = Some(m);
        }
        let log = scrollable(container(col).padding(iced::Padding { top: 8.0, bottom: 18.0, left: 0.0, right: 0.0 }))
            .id(MSG_LOG)
            .anchor_bottom()
            .on_scroll(Msg::LogScrolled)
            .style(scroll)
            .height(Length::Fill);

        // compositor
        let typing: Element<_> = if self.typing.contains_key(&f.id) {
            text(format!("{} está digitando…", f.nick)).size(12).color(MUTED).into()
        } else {
            text(" ").size(12).into()
        };
        let placeholder = if online {
            format!("Conversar com {}", f.nick)
        } else {
            format!("Escrever para {} (entrega quando ficar online)", f.nick)
        };
        let composer = self.composer_box(placeholder, true);

        let strip: Element<_> = self.call_strip(&f.id).unwrap_or_else(|| space().into());
        column![
            header,
            strip,
            log,
            container(column![composer, container(typing).padding([3, 6])].spacing(2)).padding(iced::Padding {
                top: 0.0,
                bottom: 6.0,
                left: 18.0,
                right: 18.0
            })
        ]
        .into()
    }

    /// Caixa de mensagem com bandeja de anexos (conversas e canais).
    fn composer_box(&self, placeholder: String, enabled: bool) -> Element<'_, Msg> {
        let can_send = enabled && (!self.composer.trim().is_empty() || !self.attachments.is_empty());
        let placeholder = if self.attachments.is_empty() {
            placeholder
        } else {
            "Adicionar uma legenda (Enter envia, Esc cancela)".to_string()
        };
        let tray: Element<_> = if self.attachments.is_empty() {
            space().into()
        } else {
            let mut items = row![].spacing(10);
            for (i, a) in self.attachments.iter().enumerate() {
                let preview: Element<_> = match &a.thumb {
                    Some((h, w, hh)) => container(image(h.clone()).width(*w).height(*hh).border_radius(8.0))
                        .center_x(150)
                        .height(110)
                        .into(),
                    None => container(icon(&ICONS.file, 40.0, ACCENT)).center_x(150).center_y(110).into(),
                };
                let remove = button(icon(&ICONS.trash, 14.0, BAD))
                    .padding(6)
                    .style(round_btn)
                    .on_press(Msg::RemoveAttachment(i));
                items = items.push(
                    container(column![
                        stack![preview, container(remove).width(150).align_x(alignment::Horizontal::Right)],
                        text(a.name.clone()).size(12).font(MEDIUM).wrapping(text::Wrapping::None),
                        text(ui::human_size(a.size)).size(11).color(FAINT),
                    ]
                    .spacing(4)
                    .width(150))
                    .padding(8)
                    .style(card),
                );
            }
            scrollable(items)
                .direction(scrollable::Direction::Horizontal(scrollable::Scrollbar::new().width(4).scroller_width(4)))
                .style(scroll)
                .into()
        };
        let panel: Element<_> = self.fun_panel().unwrap_or_else(|| space().into());
        let strip: Element<_> = self.shortcode_strip().unwrap_or_else(|| space().into());
        let reply: Element<_> = self.reply_bar().unwrap_or_else(|| space().into());
        container(
            column![
            reply,
            panel,
            strip,
            tray,
            row![
                tooltip(
                    button(icon(&ICONS.paperclip, 20.0, MUTED)).padding(8).style(btn_ghost).on_press_maybe(enabled.then_some(Msg::Attach)),
                    container(text("Enviar arquivo (ou arraste para a janela, ou Ctrl+V)").size(12)).padding([5, 9]).style(toast),
                    tooltip::Position::Top,
                ),
                {
                    // Enter envia; Shift+Enter quebra a linha
                    let mut ed = iced::widget::text_editor(&self.editor)
                        .id(COMPOSER)
                        .placeholder(placeholder)
                        .padding([10, 4])
                        .size(15)
                        .height(Length::Shrink)
                        .max_height(220.0)
                        .style(style::editor_bare)
                        .key_binding(|kp| {
                            use iced::widget::text_editor::Binding;
                            if let iced::keyboard::Key::Named(iced::keyboard::key::Named::Enter) = kp.key.as_ref()
                                && matches!(kp.status, iced::widget::text_editor::Status::Focused { .. })
                            {
                                return Some(if kp.modifiers.shift() { Binding::Enter } else { Binding::Custom(Msg::Send) });
                            }
                            Binding::from_key_press(kp)
                        });
                    if enabled {
                        ed = ed.on_action(Msg::Editor);
                    }
                    ed
                },
                self.fun_buttons(enabled),
                button(icon(&ICONS.send, 19.0, if can_send { ACCENT } else { FAINT }))
                    .padding(8)
                    .style(btn_ghost)
                    .on_press_maybe(can_send.then_some(Msg::Send)),
            ]
            .spacing(6)
            .align_y(Alignment::Center),
            ]
            .spacing(8),
        )
        .padding(if self.attachments.is_empty() { iced::Padding::from([4, 8]) } else { iced::Padding::from([10, 10]) })
        .style(style::composer)
        .into()
    }

    fn dm_intro<'a>(&'a self, f: &'a Friend) -> Element<'a, Msg> {
        container(
            column![
                avatar(self.avatars.get(&f.id).map(|a| &a.1), &f.nick, &f.id, 76.0),
                text(f.nick.clone()).size(26).font(BOLD),
                text(format!(
                    "Este é o começo da sua conversa com {}. As mensagens vão direto entre os dois PCs e ficam guardadas só neles.",
                    f.nick
                ))
                .size(14)
                .color(MUTED),
            ]
            .spacing(8),
        )
        .padding(iced::Padding { top: 28.0, bottom: 18.0, left: 20.0, right: 20.0 })
        .into()
    }

    fn message_view<'a>(&'a self, f: &'a Friend, m: &'a Message, grouped: bool) -> Element<'a, Msg> {
        let me_id = self.node.as_ref().map(|n| n.user_id().unwrap_or(n.id())).unwrap_or(f.id);
        let (nick, av, id) = if m.outgoing {
            (self.me_nick.as_str(), self.me_avatar.as_ref(), me_id)
        } else {
            (f.nick.as_str(), self.avatars.get(&f.id).map(|a| &a.1), f.id)
        };
        let hovered = self.hovered == Some(m.id);

        let mut body = Column::new().spacing(6);
        if m.deleted {
            body = body.push(
                text("Mensagem apagada")
                    .size(14)
                    .color(FAINT)
                    .font(iced::Font { style: iced::font::Style::Italic, ..ui::INTER }),
            );
        } else {
            if let Some(r) = &m.reply {
                body = body.push(self.reply_quote(r, ACCENT2));
            }
            if !m.body.is_empty() {
                match self.selectable_body(&m.id) {
                    Some(sel) => body = body.push(sel),
                    None => {
                        let shown = msg_ui::without_invites(&m.body).unwrap_or_else(|| m.body.clone());
                        if !shown.is_empty() {
                            // códigos e links longos sem espaço quebram na borda
                            body = body.push(text(shown).size(15).color(TEXT).line_height(1.4).wrapping(text::Wrapping::WordOrGlyph));
                        }
                    }
                }
                if let Some(cards) = self.invite_cards(&m.body) {
                    body = body.push(cards);
                }
            }
            if let Some(file) = &m.file {
                body = body.push(self.file_view(m, file));
            }
        }

        let status: Element<_> = if m.outgoing && !m.deleted {
            match m.status {
                MsgStatus::Delivered => tooltip(
                    icon(&ICONS.check_check, 14.0, GOOD),
                    container(text("Entregue").size(12)).padding([4, 8]).style(toast),
                    tooltip::Position::Top,
                )
                .into(),
                MsgStatus::Pending => tooltip(
                    icon(&ICONS.check, 14.0, FAINT),
                    container(
                        text(if self.online.contains(&f.id) {
                            "Enviando…"
                        } else {
                            "Pendente: entrega quando ficar online"
                        })
                        .size(12),
                    )
                    .padding([4, 8])
                    .style(toast),
                    tooltip::Position::Top,
                )
                .into(),
            }
        } else {
            space().into()
        };

        let line: Element<_> = if grouped {
            row![
                container(if hovered { text(ui::fmt_clock(m.ts)).size(11).color(FAINT) } else { text("").size(11) })
                    .width(56)
                    .align_x(alignment::Horizontal::Center)
                    .padding(iced::Padding { top: 4.0, ..Default::default() }),
                container(body).width(Length::Fill),
                container(status).padding([2, 4]),
            ]
            .into()
        } else {
            row![
                container(avatar(av, nick, &id, 40.0)).width(56).align_x(alignment::Horizontal::Center),
                column![
                    row![
                        text(nick.to_string()).size(15).font(SEMIBOLD).color(if m.outgoing { ACCENT2 } else { TEXT }),
                        text(ui::fmt_time(m.ts)).size(12).color(FAINT),
                    ]
                    .spacing(8)
                    .align_y(Alignment::Center),
                    body
                ]
                .spacing(3)
                .width(Length::Fill),
                container(status).padding([22, 4]),
            ]
            .into()
        };

        // ações ao passar o mouse
        let mut actions = row![].spacing(2);
        if hovered && !m.deleted {
            for a in self.extra_actions(m.id, !m.body.is_empty()) {
                actions = actions.push(a);
            }
            if !m.body.is_empty() {
                actions = actions.push(
                    button(icon(&ICONS.copy, 15.0, MUTED))
                        .padding(6)
                        .style(btn_ghost)
                        .on_press(Msg::CopyText(m.body.clone())),
                );
            }
            if m.outgoing {
                actions = actions.push(
                    button(icon(&ICONS.trash, 15.0, BAD)).padding(6).style(btn_ghost).on_press(Msg::Delete(m.id)),
                );
            }
        }
        let actions = container(actions).style(move |_| container::Style {
            background: hovered.then(|| CARD2.into()),
            border: iced::Border { radius: 8.0.into(), width: if hovered { 1.0 } else { 0.0 }, color: LINE2 },
            ..Default::default()
        });

        let content = container(row![line, container(actions).padding([0, 6])].align_y(Alignment::Start))
            .padding(iced::Padding { top: if grouped { 2.0 } else { 12.0 }, bottom: 2.0, left: 6.0, right: 12.0 })
            .width(Length::Fill)
            .style(msg_hover(hovered));
        let mut area = mouse_area(content).on_enter(Msg::Hover(Some(m.id))).on_exit(Msg::Unhover(m.id));
        if !m.deleted {
            area = area.on_right_press(Msg::X(msg_ui::XMsg::Menu(Some(m.id))));
        }
        area.into()
    }

    fn file_view<'a>(&'a self, m: &'a Message, file: &'a carillon_core::FileMeta) -> Element<'a, Msg> {
        self.file_box(m.id, m.file_path.as_ref(), m.outgoing, self.online.contains(&m.peer), file)
    }

    /// Arquivo numa mensagem (conversa ou canal). `available`: quem tem está online.
    fn file_box<'a>(
        &'a self,
        id: MsgId,
        file_path: Option<&'a String>,
        outgoing: bool,
        available: bool,
        file: &'a carillon_core::FileMeta,
    ) -> Element<'a, Msg> {
        // imagem já disponível: mostra no chat
        if is_image(&file.name)
            && let Some(p) = file_path
            && let Some((h, w, hh)) = self.media.get(p)
        {
            let img = button(self.chat_image(p, h).width(*w).height(*hh).border_radius(10.0))
                .padding(0)
                .style(|_, _| button::Style::default())
                .on_press(Msg::X(msg_ui::XMsg::ViewImage(Some(p.clone()))));
            let save = button(
                row![icon(&ICONS.download, 14.0, MUTED), text("Salvar").size(12)]
                    .spacing(6)
                    .align_y(Alignment::Center),
            )
            .padding([4, 8])
            .style(btn_ghost)
            .on_press(Msg::SaveFile(id));
            return column![
                img,
                row![
                    text(format!("{} · {}", file.name, ui::human_size(file.size))).size(12).color(FAINT),
                    save,
                    if fun_ui::is_gif(&file.name) {
                        Element::from(
                            button(row![icon(&ICONS.star, 14.0, MUTED), text("Favoritar").size(12)].spacing(6).align_y(Alignment::Center))
                                .padding([4, 8])
                                .style(btn_ghost)
                                .on_press(Msg::Fun(fun_ui::FMsg::Favorite(p.clone()))),
                        )
                    } else {
                        space().into()
                    },
                ]
                .spacing(6)
                .align_y(Alignment::Center)
            ]
            .spacing(4)
            .into();
        }
        let ic = if is_image(&file.name) { &ICONS.image } else { &ICONS.file };
        let action: Element<_> = if let Some((done, total)) = self.progress.get(&id) {
            column![
                progress_bar(0.0..=(*total as f32).max(1.0), *done as f32).girth(6).style(|_| progress_bar::Style {
                    background: LINE2.into(),
                    bar: ACCENT.into(),
                    border: iced::border::rounded(3),
                }),
                text(format!("{} de {}", ui::human_size(*done), ui::human_size(*total))).size(11).color(MUTED),
            ]
            .spacing(4)
            .width(140)
            .into()
        } else if outgoing {
            match file_path.cloned().map(PathBuf::from) {
                Some(p) if p.exists() => button(text("Mostrar").size(13).font(MEDIUM))
                    .padding([6, 12])
                    .style(btn_secondary)
                    .on_press(Msg::Reveal(p))
                    .into(),
                _ => text("enviado").size(12).color(FAINT).into(),
            }
        } else {
            let saved = file_path
                .filter(|p| std::path::Path::new(p).exists())
                .map(PathBuf::from)
                .filter(|p| self.node.as_ref().is_some_and(|n| p.starts_with(n.downloads_dir())));
            match saved {
                Some(p) => button(text("Abrir pasta").size(13).font(MEDIUM))
                    .padding([6, 12])
                    .style(btn_secondary)
                    .on_press(Msg::Reveal(p))
                    .into(),
                None => {
                    let online = available;
                    let b = button(
                        row![icon(&ICONS.download, 15.0, ACCENT_INK), text("Baixar").size(13).font(SEMIBOLD)]
                            .spacing(6)
                            .align_y(Alignment::Center),
                    )
                    .padding([6, 12])
                    .style(btn_primary)
                    .on_press_maybe(online.then_some(Msg::SaveFile(id)));
                    if online {
                        b.into()
                    } else {
                        tooltip(
                            b,
                            container(text("Disponível quando quem tem o arquivo estiver online").size(12))
                                .padding([5, 9])
                                .style(toast),
                            tooltip::Position::Top,
                        )
                        .into()
                    }
                }
            }
        };
        container(
            row![
                container(icon(ic, 22.0, ACCENT)).padding(10).style(panel(FILE_ICON_BG, 10.0)),
                column![
                    text(file.name.clone())
                        .size(14)
                        .font(MEDIUM)
                        .color(ACCENT2)
                        .wrapping(text::Wrapping::WordOrGlyph),
                    text(ui::human_size(file.size)).size(12).color(FAINT)
                ]
                .spacing(2)
                .width(Length::Fill),
                action
            ]
            .spacing(12)
            .align_y(Alignment::Center),
        )
        .padding(12)
        .max_width(440)
        .style(card)
        .into()
    }

    // ---------- modais e avisos

    fn modal_view<'a>(&'a self, m: &'a Modal) -> Element<'a, Msg> {
        let inner: Element<_> = match m {
            Modal::Account(f) => match &self.node {
                Some(n) => f.view(n),
                None => space().into(),
            },
            Modal::Settings(d) => self.profile_form(d, false),
            Modal::Guild(g) => self.guild_modal_view(g),
            Modal::CloseAsk { remember } => container(
                column![
                    row![ui::logo(40.0), text("Fechar o Carillon?").size(19).font(BOLD)].spacing(12).align_y(Alignment::Center),
                    text("Minimizado na bandeja do sistema, ele continua recebendo mensagens e chamadas. Fechado, seus amigos veem você offline.")
                        .size(14)
                        .color(MUTED),
                    iced::widget::checkbox(*remember).label("Lembrar minha escolha (dá para mudar nas Configurações)").on_toggle(Msg::CloseRemember).size(16).text_size(13),
                    row![
                        space::horizontal(),
                        button(text("Fechar o Carillon").size(14)).padding([9, 16]).style(btn_secondary).on_press(Msg::CloseChoice(false)),
                        button(text("Minimizar para a bandeja").size(14).font(SEMIBOLD))
                            .padding([9, 16])
                            .style(btn_primary)
                            .on_press(Msg::CloseChoice(true)),
                    ]
                    .spacing(10),
                ]
                .spacing(16),
            )
            .padding(24)
            .width(500)
            .style(modal_card)
            .into(),
            Modal::ConfirmRemove(id) => {
                let nick = self.friend(id).map(|f| f.nick.clone()).unwrap_or_default();
                container(
                    column![
                        text(format!("Desfazer amizade com {nick}?")).size(19).font(BOLD),
                        text("Vocês param de se ver online e não podem mais trocar mensagens. O histórico continua no seu PC.")
                            .size(14)
                            .color(MUTED),
                        row![
                            space::horizontal(),
                            button(text("Cancelar").size(14)).padding([9, 16]).style(btn_secondary).on_press(Msg::CloseModal),
                            button(text("Desfazer amizade").size(14).font(SEMIBOLD))
                                .padding([9, 16])
                                .style(btn_danger)
                                .on_press(Msg::Remove(*id)),
                        ]
                        .spacing(10),
                    ]
                    .spacing(14),
                )
                .padding(24)
                .width(440)
                .style(modal_card)
                .into()
            }
        };
        opaque(mouse_area(center(opaque(inner)).style(backdrop)).on_press(Msg::CloseModal))
    }

    fn profile_form<'a>(&'a self, d: &'a Draft, onboarding: bool) -> Element<'a, Msg> {
        let id = self.node.as_ref().map(|n| n.user_id().unwrap_or(n.id()));
        let av: Element<_> = match id {
            Some(id) => avatar(d.avatar_handle.as_ref(), if d.nick.is_empty() { "?" } else { &d.nick }, &id, 84.0),
            None => space().into(),
        };
        let pick = button(
            text(if d.avatar_handle.is_some() { "Trocar foto" } else { "Escolher foto" }).size(13).font(MEDIUM),
        )
        .padding([7, 12])
        .style(btn_secondary)
        .on_press(Msg::PickAvatar);
        let nick = text_input("Seu apelido", &d.nick)
            .on_input(Msg::DraftNick)
            .on_submit(Msg::SaveDraft)
            .padding([11, 13])
            .size(15)
            .style(style::input);
        let err: Element<_> = match &d.error {
            Some(e) => text(e.clone()).size(13).color(BAD).into(),
            None => space().into(),
        };
        let mut col = Column::new().spacing(16);
        if onboarding {
            col = col.push(
                column![
                    ui::logo(72.0),
                    text("Bem-vindo ao Carillon").size(24).font(BOLD),
                    text("Conversas, chamadas de voz e arquivos, direto entre PCs. Sem servidor central, sem conta, sem senha.")
                        .size(14)
                        .color(MUTED)
                        .align_x(alignment::Horizontal::Center),
                ]
                .spacing(8)
                .align_x(Alignment::Center),
            );
        } else {
            col = col.push(
                row![
                    text("Configurações").size(20).font(BOLD),
                    space::horizontal(),
                    button(icon(&ICONS.x, 18.0, MUTED)).padding(6).style(btn_ghost).on_press(Msg::CloseModal)
                ]
                .align_y(Alignment::Center),
            );
        }
        col = col.push(
            row![
                av,
                column![
                    text("COMO SEUS AMIGOS TE VEEM").size(11).font(SEMIBOLD).color(FAINT),
                    nick,
                    row![pick, text("PNG, JPG ou WebP. Recortamos no centro.").size(12).color(FAINT)]
                        .spacing(10)
                        .align_y(Alignment::Center),
                ]
                .spacing(8)
                .width(Length::Fill),
            ]
            .spacing(18)
            .align_y(Alignment::Center),
        );
        if !onboarding {
            col = col.push(container(space().height(1)).width(Length::Fill).style(bg(LINE)));
            col = col.push(
                row![
                    column![
                        text("Modo privado (sem relay)").size(15).font(SEMIBOLD),
                        text("Nada passa por servidores de terceiros, nem para te encontrar. Só funciona com IPv6 dos dois lados, porta aberta ou na mesma rede. Vale depois de reiniciar o app.")
                            .size(12)
                            .color(MUTED),
                    ]
                    .spacing(3)
                    .width(Length::Fill),
                    toggler(d.no_relay).on_toggle(Msg::DraftRelay).size(22),
                ]
                .spacing(16)
                .align_y(Alignment::Center),
            );
            col = col.push(
                row![
                    column![
                        text("Esconder meu IP").size(15).font(SEMIBOLD),
                        text("Tudo passa pelo relay: amigos e membros das guildas não veem seu IP, só o relay (que não lê nada, é tudo cifrado). Um pouco mais de atraso na voz. Vale depois de reiniciar o app.")
                            .size(12)
                            .color(MUTED),
                    ]
                    .spacing(3)
                    .width(Length::Fill),
                    toggler(d.hide_ip).on_toggle(Msg::DraftHideIp).size(22),
                ]
                .spacing(16)
                .align_y(Alignment::Center),
            );
            col = col.push(
                row![
                    column![
                        text("Abrir porta no roteador (UPnP)").size(15).font(SEMIBOLD),
                        text("Pede ao roteador para abrir a porta do Carillon. Ajuda a conectar direto, mas deixa a porta aberta para a internet enquanto o app roda. Vale depois de reiniciar o app.")
                            .size(12)
                            .color(MUTED),
                    ]
                    .spacing(3)
                    .width(Length::Fill),
                    toggler(d.upnp && !d.hide_ip).on_toggle_maybe((!d.hide_ip).then_some(Msg::DraftUpnp)).size(22),
                ]
                .spacing(16)
                .align_y(Alignment::Center),
            );
            if let Some(n) = &self.node {
                col = col.push(
                    row![
                        icon(&ICONS.shield, 14.0, MUTED),
                        text(format!("Mensagens guardadas cifradas neste aparelho (SQLCipher); chave {}.", n.db_key_store().label()))
                            .size(12)
                            .color(MUTED),
                    ]
                    .spacing(8)
                    .align_y(Alignment::Center),
                );
            }
            col = col.push(container(space().height(1)).width(Length::Fill).style(bg(LINE)));
            col = col.push(
                column![
                    text("ID DA SUA CONTA (NUNCA MUDA)").size(11).font(SEMIBOLD).color(FAINT),
                    text(id.map(|i| i.to_string()).unwrap_or_default())
                        .size(12)
                        .color(MUTED)
                        .wrapping(text::Wrapping::Glyph),
                    row![
                        button(text("Copiar código de amizade").size(13).font(MEDIUM))
                            .padding([7, 12])
                            .style(btn_secondary)
                            .on_press(Msg::CopyCode),
                        button(text("Abrir pasta de dados").size(13).font(MEDIUM))
                            .padding([7, 12])
                            .style(btn_secondary)
                            .on_press_maybe(self.node.as_ref().map(|n| Msg::OpenPath(n.data_dir().to_path_buf()))),
                    ]
                    .spacing(8),
                ]
                .spacing(6),
            );
            col = col.push(container(space().height(1)).width(Length::Fill).style(bg(LINE)));
            if self.tray {
                col = col.push(
                    row![
                        column![
                            text("Ao fechar a janela").size(15).font(SEMIBOLD),
                            text("Na bandeja, o Carillon continua recebendo mensagens e chamadas.").size(12).color(MUTED),
                        ]
                        .spacing(3)
                        .width(Length::Fill),
                        iced::widget::pick_list(CLOSE_OPTS.map(String::from).to_vec(), Some(d.close_action.clone()), Msg::DraftClose)
                            .text_size(13)
                            .padding([7, 10]),
                    ]
                    .spacing(16)
                    .align_y(Alignment::Center),
                );
                col = col.push(
                    row![
                        column![
                            text("Iniciar com o sistema").size(15).font(SEMIBOLD),
                            text("Abre escondido na bandeja quando você liga o computador.").size(12).color(MUTED),
                        ]
                        .spacing(3)
                        .width(Length::Fill),
                        toggler(d.autostart).on_toggle(Msg::DraftAutostart).size(22),
                    ]
                    .spacing(16)
                    .align_y(Alignment::Center),
                );
                col = col.push(container(space().height(1)).width(Length::Fill).style(bg(LINE)));
            }
            col = col.push(self.voice_settings(d));
            col = col.push(container(space().height(1)).width(Length::Fill).style(bg(LINE)));
            col = col.push(self.phone_settings());
            col = col.push(container(space().height(1)).width(Length::Fill).style(bg(LINE)));
            col = col.push(self.updates_view());
            col = col.push(container(space().height(1)).width(Length::Fill).style(bg(LINE)));
            col = col.push(self.security_view(d));
        }
        col = col.push(err);
        col = col.push(row![
            space::horizontal(),
            button(text(if onboarding { "Começar" } else { "Salvar" }).size(15).font(SEMIBOLD))
                .padding([10, 22])
                .style(btn_primary)
                .on_press_maybe((!d.nick.trim().is_empty()).then_some(Msg::SaveDraft)),
        ]);
        container(scrollable(container(col).padding(iced::Padding { right: 12.0, ..Default::default() })).id(iced::widget::Id::new("settings-scroll")).style(scroll))
            .padding(iced::Padding { top: 26.0, bottom: 26.0, left: 26.0, right: 14.0 })
            .width(560)
            .max_height(700)
            .style(modal_card)
            .into()
    }

    fn voice_settings<'a>(&'a self, d: &'a Draft) -> Element<'a, Msg> {
        let mic = (self.vc.levels.mic * 100.0) as u16;
        let mut col = column![
            text("VOZ E ÁUDIO").size(11).font(SEMIBOLD).color(FAINT),
            row![
                column![
                    text("Microfone").size(13).font(MEDIUM),
                    iced::widget::pick_list(d.ins.clone(), Some(d.voice_in.clone()), Msg::DraftVoiceIn).text_size(13).padding([7, 10]),
                ]
                .spacing(5)
                .width(Length::Fill),
                column![
                    text("Saída").size(13).font(MEDIUM),
                    iced::widget::pick_list(d.outs.clone(), Some(d.voice_out.clone()), Msg::DraftVoiceOut).text_size(13).padding([7, 10]),
                ]
                .spacing(5)
                .width(Length::Fill),
            ]
            .spacing(12),
            row![
                column![
                    text("Câmera").size(13).font(MEDIUM),
                    iced::widget::pick_list(d.cams.clone(), Some(d.camera.clone()), Msg::DraftCamera).text_size(13).padding([7, 10]),
                ]
                .spacing(5)
                .width(Length::Fill),
                text(if d.cams.len() > 1 { "A câmera só liga quando você clica no botão de câmera numa chamada." } else { "Nenhuma câmera encontrada neste computador." })
                    .size(12)
                    .color(FAINT)
                    .width(Length::Fill),
            ]
            .spacing(12)
            .align_y(Alignment::End),
            row![
                column![
                    text("Supressão de ruído").size(15).font(SEMIBOLD),
                    text("Tira ventilador, teclado e chiado do microfone (RNNoise). Só transmite quando você fala.")
                        .size(12)
                        .color(MUTED),
                ]
                .spacing(3)
                .width(Length::Fill),
                toggler(d.noise).on_toggle(Msg::DraftNoise).size(22),
            ]
            .spacing(16)
            .align_y(Alignment::Center),
            row![
                column![
                    text("Cancelamento de eco").size(15).font(SEMIBOLD),
                    text("Usando caixa de som em vez de fone? Tira do microfone o que sai dela, para os outros não se ouvirem de volta.")
                        .size(12)
                        .color(MUTED),
                ]
                .spacing(3)
                .width(Length::Fill),
                toggler(d.echo).on_toggle(Msg::DraftEcho).size(22),
            ]
            .spacing(16)
            .align_y(Alignment::Center),
        ]
        .spacing(12);
        if self.vc.engine.is_some() {
            col = col.push(
                row![
                    text("Seu microfone agora").size(12).color(MUTED),
                    voice_ui::meter(mic, self.vc.levels.me_speaking, 6.0),
                ]
                .spacing(10)
                .align_y(Alignment::Center),
            );
        } else {
            col = col.push(text("Microfone e saída valem na hora, mesmo no meio de uma chamada.").size(12).color(FAINT));
        }
        col.into()
    }

    fn updates_view(&self) -> Element<'_, Msg> {
        let auto = self.node.as_ref().is_some_and(|n| n.flag("auto_update", true));
        let status: Option<(String, iced::Color)> = match &self.upd {
            Some(update::State::Checking) => Some(("Procurando…".into(), MUTED)),
            Some(update::State::UpToDate) => Some(("Você está na versão mais nova.".into(), GOOD)),
            Some(update::State::Available(m)) => Some((format!("Versão {} disponível.", m.version), ACCENT2)),
            Some(update::State::Downloading { version, .. }) => Some((format!("Baixando {version}…"), ACCENT2)),
            Some(update::State::Ready(v)) => Some((format!("{v} instalada: reabra o app."), GOOD)),
            Some(update::State::Failed(e)) => Some((e.clone(), BAD)),
            None => None,
        };
        let mut line = row![
            button(text("Procurar atualizações").size(13).font(MEDIUM))
                .padding([7, 12])
                .style(btn_secondary)
                .on_press_maybe(
                    (!matches!(self.upd, Some(update::State::Checking | update::State::Downloading { .. })))
                        .then_some(Msg::UpdCheck(true))
                ),
        ]
        .spacing(12)
        .align_y(Alignment::Center);
        if let Some(update::State::Ready(_)) = self.upd {
            line = line.push(
                button(text("Reiniciar agora").size(13).font(SEMIBOLD))
                    .padding([7, 12])
                    .style(btn_primary)
                    .on_press(Msg::UpdRestart),
            );
        }
        if let Some((s, c)) = status {
            line = line.push(text(s).size(12).color(c));
        }
        column![
            text("ATUALIZAÇÕES").size(11).font(SEMIBOLD).color(FAINT),
            row![
                column![
                    text(format!("Carillon {}", update::CURRENT)).size(15).font(SEMIBOLD),
                    text("Atualizar sozinho: baixa em segundo plano e confere a assinatura do projeto antes de instalar.")
                        .size(12)
                        .color(MUTED),
                ]
                .spacing(3)
                .width(Length::Fill),
                toggler(auto).on_toggle(Msg::SetAutoUpdate).size(22),
            ]
            .spacing(16)
            .align_y(Alignment::Center),
            line,
        ]
        .spacing(10)
        .into()
    }

    fn security_view<'a>(&'a self, d: &'a Draft) -> Element<'a, Msg> {
        let (dev_name, since) = self
            .node
            .as_ref()
            .and_then(|n| n.device_info())
            .map(|(n, t)| (n, ui::fmt_time(t)))
            .unwrap_or_default();
        let mut col = column![
            text("SEGURANÇA").size(11).font(SEMIBOLD).color(FAINT),
            row![
                icon(&ICONS.check, 16.0, GOOD),
                column![
                    text(format!("Este aparelho: {dev_name}")).size(14).font(MEDIUM),
                    text(format!("Autorizado pela sua frase {since}")).size(12).color(MUTED),
                ]
                .spacing(1),
            ]
            .spacing(10)
            .align_y(Alignment::Center),
        ]
        .spacing(10);
        match d.sec {
            None => {
                col = col.push(
                    row![
                        button(row![icon(&ICONS.download, 15.0, TEXT), text("Exportar backup").size(13).font(MEDIUM)].spacing(7).align_y(Alignment::Center))
                            .padding([8, 12])
                            .style(btn_secondary)
                            .on_press(Msg::SecOpen(Some(Sec::Export))),
                        button(row![icon(&ICONS.x, 15.0, BAD), text("Revogar outros aparelhos").size(13).font(MEDIUM)].spacing(7).align_y(Alignment::Center))
                            .padding([8, 12])
                            .style(btn_danger)
                            .on_press(Msg::SecOpen(Some(Sec::Revoke))),
                    ]
                    .spacing(8),
                );
            }
            Some(Sec::Export) => {
                col = col.push(
                    container(
                        column![
                            text("Exportar backup").size(15).font(SEMIBOLD),
                            text("Um arquivo .carillon com seus amigos, conversas e a chave deste aparelho, trancado por uma senha. Serve para formatar o PC sem perder nada.")
                                .size(12)
                                .color(MUTED),
                            text_input("Senha (mínimo 8 caracteres)", &d.pw1)
                                .secure(true)
                                .on_input(Msg::SecPw1)
                                .padding([10, 12])
                                .size(14)
                                .style(style::input),
                            text_input("Repita a senha", &d.pw2)
                                .secure(true)
                                .on_input(Msg::SecPw2)
                                .on_submit(Msg::SecExport)
                                .padding([10, 12])
                                .size(14)
                                .style(style::input),
                            row![
                                space::horizontal(),
                                button(text("Cancelar").size(13)).padding([8, 14]).style(btn_secondary).on_press(Msg::SecOpen(None)),
                                button(text(if d.busy { "Salvando…" } else { "Escolher onde salvar" }).size(13).font(SEMIBOLD))
                                    .padding([8, 14])
                                    .style(btn_primary)
                                    .on_press_maybe((!d.busy && !d.pw1.is_empty()).then_some(Msg::SecExport)),
                            ]
                            .spacing(8),
                        ]
                        .spacing(10),
                    )
                    .padding(14)
                    .style(card),
                );
            }
            Some(Sec::Revoke) => {
                col = col.push(
                    container(
                        column![
                            text("Revogar outros aparelhos").size(15).font(SEMIBOLD),
                            text("Todos os outros PCs da sua conta (perdidos, roubados ou cópias) deixam de ser aceitos pelos seus amigos. Este continua. Para provar que a conta é sua, digite a frase de recuperação.")
                                .size(12)
                                .color(MUTED),
                            text_input("as 24 palavras da sua frase", &d.phrase)
                                .on_input(Msg::SecPhrase)
                                .on_submit(Msg::SecRevoke)
                                .padding([10, 12])
                                .size(14)
                                .style(style::input),
                            row![
                                space::horizontal(),
                                button(text("Cancelar").size(13)).padding([8, 14]).style(btn_secondary).on_press(Msg::SecOpen(None)),
                                button(text("Revogar").size(13).font(SEMIBOLD))
                                    .padding([8, 14])
                                    .style(btn_danger)
                                    .on_press_maybe((!d.phrase.trim().is_empty()).then_some(Msg::SecRevoke)),
                            ]
                            .spacing(8),
                        ]
                        .spacing(10),
                    )
                    .padding(14)
                    .style(card),
                );
            }
        }
        match &d.sec_msg {
            Some(Ok(s)) => col = col.push(text(s.clone()).size(13).color(GOOD)),
            Some(Err(s)) => col = col.push(text(s.clone()).size(13).color(BAD)),
            None => {}
        }
        col.into()
    }

    fn toasts_view(&self) -> Element<'_, Msg> {
        let mut col = Column::new().spacing(8).align_x(Alignment::End);
        for t in &self.toasts {
            col = col.push(
                container(
                    row![
                        icon(&ICONS.bell, 16.0, if t.danger { BAD } else { ACCENT }),
                        text(t.text.clone()).size(13),
                        button(icon(&ICONS.x, 14.0, MUTED)).padding(4).style(btn_ghost).on_press(Msg::DismissToast(t.id)),
                    ]
                    .spacing(10)
                    .align_y(Alignment::Center),
                )
                .style(if t.danger { toast_danger } else { toast })
                .padding([10, 12])
                .max_width(420)
            );
        }
        container(col)
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(alignment::Horizontal::Right)
            .align_y(alignment::Vertical::Bottom)
            .padding(iced::Padding { top: 0.0, right: 20.0, bottom: 86.0, left: 0.0 })
            .into()
    }
}

fn empty_state<'a>(title: &'a str, sub: &'a str, show_add: bool) -> Element<'a, Msg> {
    let mut col = column![
        ui::logo(110.0),
        text(title).size(18).font(SEMIBOLD),
        text(sub).size(14).color(MUTED),
    ]
    .spacing(10)
    .align_x(Alignment::Center);
    if show_add {
        col = col.push(
            button(text("Adicionar amigo").size(14).font(SEMIBOLD))
                .padding([9, 16])
                .style(btn_primary)
                .on_press(Msg::Open(View::Friends(Tab::Add))),
        );
    }
    center(col).into()
}

fn notify(title: &str, body: &str) {
    let (title, body) = (title.to_string(), body.chars().take(200).collect::<String>());
    std::thread::spawn(move || {
        let _ = notify_rust::Notification::new().appname("Carillon").summary(&title).body(&body).show();
    });
}

/// Com `anchor_bottom`, o deslocamento é contado de baixo: START = fim da conversa.
fn to_bottom() -> Task<Msg> {
    operation::snap_to(MSG_LOG, scrollable::RelativeOffset::START)
}
