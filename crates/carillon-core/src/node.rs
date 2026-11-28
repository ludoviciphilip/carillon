//! O nó Carillon: identidade, conexões com amigos, mensagens e arquivos.

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow, bail};
use iroh::{
    Endpoint, EndpointAddr, EndpointId, RelayMode, SecretKey, TransportAddr,
    endpoint::{Connection, RecvStream, SendStream, presets},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    sync::mpsc,
};
use tracing::{debug, info};

use crate::{
    code::Invite,
    proto::{
        self, ALPN, FileMeta, FileRequest, MsgId, PROTO_VERSION, STREAM_CONTROL, STREAM_FILE, Wire,
        read_frame, write_frame,
    },
    store::{Friend, FriendState, Message, MsgStatus, Store, now_ms},
};

/// Imagens até este tamanho são baixadas sozinhas para aparecer no chat.
pub const AUTO_DOWNLOAD_IMAGE: u64 = 12 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct Config {
    pub data_dir: PathBuf,
    pub downloads_dir: PathBuf,
    /// Força o modo sem relay (senão usa o que está salvo nas configurações).
    pub no_relay: Option<bool>,
}

impl Config {
    /// `CARILLON_DATA_DIR` / `CARILLON_DOWNLOADS` sobrescrevem os padrões do sistema.
    pub fn from_env() -> Self {
        let data_dir = std::env::var_os("CARILLON_DATA_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| dirs::data_dir().unwrap_or_else(|| ".".into()).join("Carillon"));
        let downloads_dir = std::env::var_os("CARILLON_DOWNLOADS")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                dirs::download_dir().unwrap_or_else(|| data_dir.join("downloads")).join("Carillon")
            });
        let no_relay = std::env::var("CARILLON_NO_RELAY").ok().map(|v| v == "1");
        Config { data_dir, downloads_dir, no_relay }
    }
}

#[derive(Debug, Clone)]
pub enum Event {
    /// Conectado (ou não) a um relay.
    Network { relay: bool },
    FriendsChanged,
    Presence { peer: EndpointId, online: bool },
    /// Mensagem nova ou alterada (status, apagada, arquivo baixado).
    Message { peer: EndpointId, id: MsgId, new: bool },
    Typing { peer: EndpointId },
    FileProgress { id: MsgId, done: u64, total: u64 },
    FileSaved { id: MsgId, path: PathBuf },
    Notice(String),
}

#[derive(Clone)]
struct Session {
    conn: Connection,
    tx: mpsc::UnboundedSender<Wire>,
    initiator: EndpointId,
    since: Instant,
}

impl Session {
    fn alive(&self) -> bool {
        self.conn.close_reason().is_none() && !self.tx.is_closed()
    }
}

struct Inner {
    ep: Endpoint,
    store: Store,
    cfg: Config,
    no_relay: bool,
    me: Mutex<(String, Vec<u8>)>,
    sessions: Mutex<HashMap<EndpointId, Session>>,
    dialing: Mutex<HashSet<EndpointId>>,
    backoff: Mutex<HashMap<EndpointId, (Instant, Duration)>>,
    transfers: Mutex<HashSet<MsgId>>,
    closed: std::sync::atomic::AtomicBool,
    typing_sent: Mutex<HashMap<EndpointId, Instant>>,
    events: mpsc::UnboundedSender<Event>,
}

/// Alça clonável para o nó (a UI guarda uma).
#[derive(Clone)]
pub struct Node {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for Node {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Node({})", self.inner.ep.id().fmt_short())
    }
}

fn load_or_create_key(path: &Path) -> Result<SecretKey> {
    if let Ok(b) = std::fs::read(path)
        && let Ok(arr) = <[u8; 32]>::try_from(b.as_slice())
    {
        return Ok(SecretKey::from_bytes(&arr));
    }
    let key = SecretKey::generate();
    std::fs::write(path, key.to_bytes()).with_context(|| format!("salvando {}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(key)
}

fn default_nick() -> String {
    std::env::var("USERNAME")
        .or_else(|_| std::env::var("USER"))
        .unwrap_or_else(|_| "Alguém".into())
}

impl Node {
    pub async fn start(cfg: Config) -> Result<(Node, mpsc::UnboundedReceiver<Event>)> {
        std::fs::create_dir_all(&cfg.data_dir)?;
        std::fs::create_dir_all(cfg.data_dir.join("media"))?;
        let store = Store::open(&cfg.data_dir.join("carillon.db"))?;
        let key = load_or_create_key(&cfg.data_dir.join("identity.key"))?;
        let no_relay = cfg
            .no_relay
            .unwrap_or_else(|| store.kv_get("no_relay").ok().flatten().is_some_and(|v| v == [1]));

        // Porta fixa por instalação: códigos antigos continuam válidos
        // (essencial no modo sem relay, onde não há descoberta).
        let saved_port = store
            .kv_get("port")?
            .and_then(|v| <[u8; 2]>::try_from(v.as_slice()).ok())
            .map(u16::from_be_bytes);
        let mut candidates: Vec<u16> = saved_port.into_iter().collect();
        candidates.extend((0..4).map(|_| rand::random_range(30000..60000)));
        let mut bound = None;
        for port in candidates {
            let builder = if no_relay {
                Endpoint::builder(presets::Minimal).relay_mode(RelayMode::Disabled)
            } else {
                Endpoint::builder(presets::N0)
            };
            let builder = builder
                .secret_key(key.clone())
                .alpns(vec![ALPN.to_vec()])
                .clear_ip_transports()
                .bind_addr(std::net::SocketAddr::from(([0, 0, 0, 0], port)))?
                .bind_addr(std::net::SocketAddr::from((std::net::Ipv6Addr::UNSPECIFIED, port)))?;
            match builder.bind().await {
                Ok(ep) => {
                    store.kv_set("port", &port.to_be_bytes())?;
                    bound = Some(ep);
                    break;
                }
                Err(e) => debug!(port, "porta ocupada: {e}"),
            }
        }
        let ep = match bound {
            Some(ep) => ep,
            None => {
                let builder = if no_relay {
                    Endpoint::builder(presets::Minimal).relay_mode(RelayMode::Disabled)
                } else {
                    Endpoint::builder(presets::N0)
                };
                builder.secret_key(key).alpns(vec![ALPN.to_vec()]).bind().await?
            }
        };

        let nick = store
            .kv_get("nick")?
            .map(|v| String::from_utf8_lossy(&v).into_owned())
            .unwrap_or_else(default_nick);
        let avatar = store.kv_get("avatar")?.unwrap_or_default();
        let (tx, rx) = mpsc::unbounded_channel();
        let node = Node {
            inner: Arc::new(Inner {
                ep,
                store,
                cfg,
                no_relay,
                me: Mutex::new((nick, avatar)),
                sessions: Default::default(),
                dialing: Default::default(),
                backoff: Default::default(),
                transfers: Default::default(),
                closed: Default::default(),
                typing_sent: Default::default(),
                events: tx,
            }),
        };
        info!(id = %node.id(), no_relay, "nó iniciado");

        // relay
        if !no_relay {
            let n = node.clone();
            tokio::spawn(async move {
                let ok = tokio::time::timeout(Duration::from_secs(15), n.inner.ep.online()).await.is_ok();
                n.emit(Event::Network { relay: ok });
            });
        } else {
            node.emit(Event::Network { relay: false });
        }
        // conexões de entrada
        {
            let n = node.clone();
            tokio::spawn(async move { n.accept_loop().await });
        }
        // reconexão com amigos
        {
            let n = node.clone();
            tokio::spawn(async move { n.reconnect_loop().await });
        }
        Ok((node, rx))
    }

    /// Fecha todas as conexões (avisando os amigos) e para as tarefas.
    pub async fn shutdown(&self) {
        self.inner.closed.store(true, std::sync::atomic::Ordering::SeqCst);
        self.inner.ep.close().await;
    }

    fn emit(&self, e: Event) {
        let _ = self.inner.events.send(e);
    }

    // ---------- consultas (síncronas, rápidas) ----------

    pub fn id(&self) -> EndpointId {
        self.inner.ep.id()
    }

    pub fn no_relay(&self) -> bool {
        self.inner.no_relay
    }

    pub fn data_dir(&self) -> &Path {
        &self.inner.cfg.data_dir
    }

    pub fn downloads_dir(&self) -> &Path {
        &self.inner.cfg.downloads_dir
    }

    pub fn me(&self) -> (String, Vec<u8>) {
        self.inner.me.lock().unwrap().clone()
    }

    /// Código de amizade atual (muda se os endereços mudarem; o ID não muda).
    pub fn my_code(&self) -> String {
        let mut addr = self.inner.ep.addr();
        // Endereços de link-local e loopback não servem para ninguém.
        let keep: Vec<TransportAddr> = addr
            .addrs
            .iter()
            .filter(|a| match a {
                TransportAddr::Ip(s) => !s.ip().is_loopback() && !is_link_local(&s.ip()),
                _ => true,
            })
            .cloned()
            .collect();
        addr = EndpointAddr::from_parts(addr.id, keep);
        Invite { addr, nick: self.me().0 }.encode()
    }

    pub fn friends(&self) -> Vec<Friend> {
        self.inner.store.friends().unwrap_or_default()
    }

    pub fn friend(&self, id: &EndpointId) -> Option<Friend> {
        self.inner.store.friend(id).ok().flatten()
    }

    pub fn messages(&self, peer: &EndpointId, limit: usize) -> Vec<Message> {
        self.inner.store.messages(peer, limit).unwrap_or_default()
    }

    pub fn message(&self, id: &MsgId) -> Option<Message> {
        self.inner.store.message(id).ok().flatten()
    }

    pub fn is_online(&self, peer: &EndpointId) -> bool {
        self.inner.sessions.lock().unwrap().get(peer).is_some_and(|s| s.alive())
    }

    /// Caminho atual com o amigo: (direto?, RTT).
    pub fn path_info(&self, peer: &EndpointId) -> Option<(bool, Duration)> {
        let s = self.inner.sessions.lock().unwrap().get(peer)?.clone();
        let paths = s.conn.paths();
        let p = paths.iter().find(|p| p.is_selected())?;
        Some((p.is_ip(), p.rtt()))
    }

    pub fn is_transferring(&self, id: &MsgId) -> bool {
        self.inner.transfers.lock().unwrap().contains(id)
    }

    // ---------- ações ----------

    pub fn set_profile(&self, nick: &str, avatar: Option<Vec<u8>>) -> Result<()> {
        let nick = nick.trim();
        if nick.is_empty() {
            bail!("o apelido não pode ficar vazio");
        }
        let nick: String = nick.chars().take(32).collect();
        let s = &self.inner.store;
        s.kv_set("nick", nick.as_bytes())?;
        let avatar = {
            let mut me = self.inner.me.lock().unwrap();
            me.0 = nick.clone();
            if let Some(a) = avatar {
                s.kv_set("avatar", &a)?;
                me.1 = a;
            }
            me.1.clone()
        };
        self.broadcast(Wire::Profile { nick, avatar });
        Ok(())
    }

    /// Já passou pela tela de boas-vindas?
    pub fn onboarded(&self) -> bool {
        self.inner.store.kv_get("onboarded").ok().flatten().is_some()
    }

    pub fn set_onboarded(&self) -> Result<()> {
        self.inner.store.kv_set("onboarded", &[1])
    }

    pub fn set_no_relay(&self, v: bool) -> Result<()> {
        self.inner.store.kv_set("no_relay", &[v as u8])
    }

    pub fn add_friend(&self, code: &str) -> Result<String> {
        let inv = Invite::decode(code)?;
        let id = inv.addr.id;
        if id == self.id() {
            bail!("esse é o seu próprio código");
        }
        if let Some(f) = self.friend(&id) {
            match f.state {
                FriendState::Friend => bail!("{} já é seu amigo", f.nick),
                FriendState::Outgoing => {
                    self.dial_soon(id);
                    bail!("o pedido para {} já foi enviado", f.nick)
                }
                FriendState::Incoming => {
                    self.accept_friend(&id)?;
                    return Ok(f.nick);
                }
            }
        }
        self.inner.store.upsert_friend(&id, &inv.nick, FriendState::Outgoing, Some(code.trim()))?;
        self.emit(Event::FriendsChanged);
        if let Some(s) = self.session(&id) {
            let _ = s.tx.send(Wire::FriendRequest);
        } else {
            self.dial_soon(id);
        }
        Ok(inv.nick)
    }

    pub fn accept_friend(&self, id: &EndpointId) -> Result<()> {
        self.inner.store.set_friend_state(id, FriendState::Friend)?;
        self.emit(Event::FriendsChanged);
        if let Some(s) = self.session(id) {
            let _ = s.tx.send(Wire::FriendAccept);
            self.flush(id, &s);
            self.emit(Event::Presence { peer: *id, online: true });
        } else {
            self.dial_soon(*id);
        }
        Ok(())
    }

    /// Recusa pedido ou desfaz amizade. O histórico de mensagens fica.
    pub fn remove_friend(&self, id: &EndpointId) -> Result<()> {
        self.inner.store.remove_friend(id)?;
        self.emit(Event::FriendsChanged);
        if let Some(s) = self.session(id) {
            let _ = s.tx.send(Wire::FriendRemove);
            let conn = s.conn.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(500)).await;
                conn.close(0u32.into(), b"removido");
            });
        }
        Ok(())
    }

    pub fn mark_read(&self, peer: &EndpointId) {
        if self.friend(peer).is_some_and(|f| f.unread > 0) {
            let _ = self.inner.store.clear_unread(peer);
            self.emit(Event::FriendsChanged);
        }
    }

    pub fn send_text(&self, peer: &EndpointId, body: &str) -> Result<MsgId> {
        let body = body.trim();
        if body.is_empty() {
            bail!("mensagem vazia");
        }
        self.send(peer, body.to_string(), None, None)
    }

    /// Calcula o hash (pode demorar em arquivos grandes) e envia a oferta.
    pub async fn send_file(&self, peer: &EndpointId, path: PathBuf, caption: &str) -> Result<MsgId> {
        let meta = tokio::task::spawn_blocking({
            let path = path.clone();
            move || -> Result<FileMeta> {
                let size = std::fs::metadata(&path)?.len();
                let mut h = blake3::Hasher::new();
                h.update_mmap_rayon_free(&path)?;
                let name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "arquivo".into());
                Ok(FileMeta { name, size, hash: *h.finalize().as_bytes() })
            }
        })
        .await??;
        self.send(
            peer,
            caption.trim().to_string(),
            Some(meta),
            Some(path.to_string_lossy().into_owned()),
        )
    }

    fn send(
        &self,
        peer: &EndpointId,
        body: String,
        file: Option<FileMeta>,
        file_path: Option<String>,
    ) -> Result<MsgId> {
        let f = self.friend(peer).ok_or_else(|| anyhow!("contato desconhecido"))?;
        if f.state != FriendState::Friend {
            bail!("vocês ainda não são amigos");
        }
        let m = Message {
            id: proto::new_msg_id(),
            peer: *peer,
            outgoing: true,
            ts: now_ms(),
            body,
            file,
            file_path,
            status: MsgStatus::Pending,
            deleted: false,
        };
        self.inner.store.insert_message(&m)?;
        self.emit(Event::Message { peer: *peer, id: m.id, new: true });
        self.emit(Event::FriendsChanged);
        if let Some(s) = self.session(peer) {
            let _ = s.tx.send(Wire::Dm { id: m.id, ts: m.ts, body: m.body.clone(), file: m.file.clone() });
        } else {
            self.dial_soon(*peer);
        }
        Ok(m.id)
    }

    /// Apaga para os dois lados (só mensagens minhas).
    pub fn delete_message(&self, id: &MsgId) -> Result<()> {
        let m = self.message(id).ok_or_else(|| anyhow!("mensagem não existe"))?;
        if !m.outgoing {
            bail!("só dá para apagar mensagens suas");
        }
        self.inner.store.mark_deleted(id)?;
        self.emit(Event::Message { peer: m.peer, id: *id, new: false });
        if let Some(s) = self.session(&m.peer) {
            let _ = s.tx.send(Wire::Delete { id: *id });
        }
        Ok(())
    }

    pub fn typing(&self, peer: &EndpointId) {
        let mut t = self.inner.typing_sent.lock().unwrap();
        if t.get(peer).is_some_and(|i| i.elapsed() < Duration::from_secs(3)) {
            return;
        }
        t.insert(*peer, Instant::now());
        drop(t);
        if let Some(s) = self.session(peer) {
            let _ = s.tx.send(Wire::Typing);
        }
    }

    /// Baixa (ou copia, se já estiver em cache) o arquivo para a pasta de downloads.
    pub fn save_file(&self, id: &MsgId) -> Result<()> {
        let m = self.message(id).ok_or_else(|| anyhow!("mensagem não existe"))?;
        let meta = m.file.clone().ok_or_else(|| anyhow!("sem arquivo"))?;
        if let Some(p) = &m.file_path
            && Path::new(p).exists()
        {
            if m.outgoing || Path::new(p).starts_with(&self.inner.cfg.downloads_dir) {
                self.emit(Event::FileSaved { id: *id, path: p.into() });
                return Ok(());
            }
            std::fs::create_dir_all(&self.inner.cfg.downloads_dir)?;
            let dest = unique_path(&self.inner.cfg.downloads_dir, &meta.name);
            std::fs::copy(p, &dest)?;
            self.emit(Event::FileSaved { id: *id, path: dest });
            return Ok(());
        }
        let n = self.clone();
        let dir = self.inner.cfg.downloads_dir.clone();
        let id = *id;
        tokio::spawn(async move {
            if let Err(e) = n.download(id, dir).await {
                n.emit(Event::Notice(format!("Não deu para baixar {}: {e:#}", meta.name)));
            }
        });
        Ok(())
    }

    // ---------- rede ----------

    fn session(&self, peer: &EndpointId) -> Option<Session> {
        self.inner.sessions.lock().unwrap().get(peer).filter(|s| s.alive()).cloned()
    }

    fn broadcast(&self, w: Wire) {
        for s in self.inner.sessions.lock().unwrap().values() {
            let _ = s.tx.send(w.clone());
        }
    }

    fn dial_soon(&self, peer: EndpointId) {
        self.inner.backoff.lock().unwrap().remove(&peer);
        let n = self.clone();
        tokio::spawn(async move { n.dial(peer).await });
    }

    async fn dial(&self, peer: EndpointId) {
        if self.session(&peer).is_some() || !self.inner.dialing.lock().unwrap().insert(peer) {
            return;
        }
        let res = self.dial_inner(peer).await;
        self.inner.dialing.lock().unwrap().remove(&peer);
        let mut b = self.inner.backoff.lock().unwrap();
        match res {
            Ok(()) => {
                b.remove(&peer);
            }
            Err(e) => {
                debug!(peer = %peer.fmt_short(), "falha ao conectar: {e:#}");
                let d = b.get(&peer).map(|(_, d)| (*d * 2).min(Duration::from_secs(45)));
                let d = d.unwrap_or(Duration::from_secs(10));
                b.insert(peer, (Instant::now() + d, d));
            }
        }
    }

    async fn dial_inner(&self, peer: EndpointId) -> Result<()> {
        let mut addr = EndpointAddr::new(peer);
        if let Some(code) = self.friend(&peer).and_then(|f| f.code)
            && let Ok(inv) = Invite::decode(&code)
        {
            addr = addr.with_addrs(inv.addr.addrs.iter().cloned());
        }
        let conn = tokio::time::timeout(Duration::from_secs(20), self.inner.ep.connect(addr, ALPN))
            .await
            .map_err(|_| anyhow!("tempo esgotado"))??;
        let (mut send, recv) = conn.open_bi().await?;
        send.write_u8(STREAM_CONTROL).await?;
        let me = self.id();
        let n = self.clone();
        tokio::spawn(async move {
            if let Err(e) = n.run_session(conn, send, recv, me).await {
                debug!(peer = %peer.fmt_short(), "sessão terminou: {e:#}");
            }
        });
        Ok(())
    }

    async fn reconnect_loop(&self) {
        let mut tick = tokio::time::interval(Duration::from_secs(5));
        loop {
            tick.tick().await;
            if self.inner.closed.load(std::sync::atomic::Ordering::SeqCst) {
                return;
            }
            let now = Instant::now();
            for f in self.friends() {
                if f.state == FriendState::Incoming || self.session(&f.id).is_some() {
                    continue;
                }
                let due = self
                    .inner
                    .backoff
                    .lock()
                    .unwrap()
                    .get(&f.id)
                    .is_none_or(|(t, _)| *t <= now);
                if due {
                    let n = self.clone();
                    tokio::spawn(async move { n.dial(f.id).await });
                }
            }
        }
    }

    async fn accept_loop(&self) {
        while let Some(incoming) = self.inner.ep.accept().await {
            let n = self.clone();
            tokio::spawn(async move {
                let conn = match incoming.await {
                    Ok(c) => c,
                    Err(e) => {
                        debug!("conexão de entrada falhou: {e}");
                        return;
                    }
                };
                let peer = conn.remote_id();
                let first = tokio::time::timeout(Duration::from_secs(15), conn.accept_bi()).await;
                let Ok(Ok((send, mut recv))) = first else {
                    conn.close(1u32.into(), b"sem controle");
                    return;
                };
                match recv.read_u8().await {
                    Ok(STREAM_CONTROL) => {
                        if let Err(e) = n.run_session(conn, send, recv, peer).await {
                            debug!(peer = %peer.fmt_short(), "sessão terminou: {e:#}");
                        }
                    }
                    _ => conn.close(1u32.into(), b"protocolo"),
                }
            });
        }
    }

    /// Escolhe uma conexão quando os dois lados discaram ao mesmo tempo: fica a
    /// iniciada pelo menor ID (a regra é igual dos dois lados). Se a antiga já
    /// tem alguns segundos, o outro lado só discou porque a perdeu (queda,
    /// app fechado à força): a nova vence.
    fn register(&self, peer: EndpointId, sess: &Session) -> bool {
        let mut map = self.inner.sessions.lock().unwrap();
        if let Some(old) = map.get(&peer)
            && old.alive()
            && old.since.elapsed() < Duration::from_secs(5)
        {
            let me = self.id();
            let pref = if me.as_bytes() < peer.as_bytes() { me } else { peer };
            if old.initiator == pref && sess.initiator != pref {
                return false;
            }
            old.conn.close(2u32.into(), b"substituida");
        } else if let Some(old) = map.get(&peer) {
            old.conn.close(2u32.into(), b"substituida");
        }
        map.insert(peer, sess.clone());
        true
    }

    async fn run_session(
        &self,
        conn: Connection,
        mut send: SendStream,
        mut recv: RecvStream,
        initiator: EndpointId,
    ) -> Result<()> {
        let peer = conn.remote_id();
        let (nick, avatar) = self.me();
        let code = self.my_code();
        write_frame(&mut send, &Wire::Hello { version: PROTO_VERSION, nick, avatar, code }).await?;
        let hello = tokio::time::timeout(Duration::from_secs(15), read_frame::<Wire>(&mut recv))
            .await
            .map_err(|_| anyhow!("sem hello"))??;
        let Some(Wire::Hello { nick: their_nick, avatar: their_avatar, code: their_code, .. }) = hello else {
            bail!("esperava hello");
        };
        // Guarda os endereços atuais do amigo (para discar de volta no futuro).
        let their_code = Invite::decode(&their_code)
            .ok()
            .filter(|inv| inv.addr.id == peer)
            .map(|_| their_code);
        let their_nick: String = their_nick.chars().take(32).collect();
        let their_avatar = if their_avatar.len() <= 256 * 1024 { their_avatar } else { Vec::new() };

        let (tx, mut rx) = mpsc::unbounded_channel::<Wire>();
        let sess = Session { conn: conn.clone(), tx: tx.clone(), initiator, since: Instant::now() };
        if !self.register(peer, &sess) {
            conn.close(2u32.into(), b"duplicada");
            return Ok(());
        }
        // escritor
        tokio::spawn(async move {
            while let Some(w) = rx.recv().await {
                if write_frame(&mut send, &w).await.is_err() {
                    break;
                }
            }
            let _ = send.finish();
        });

        // relação
        let state = self.friend(&peer).map(|f| f.state);
        if state.is_some() {
            let _ = self.inner.store.set_friend_profile(&peer, &their_nick, &their_avatar);
            if let Some(c) = &their_code {
                let _ = self.inner.store.set_friend_code(&peer, c);
            }
            self.emit(Event::FriendsChanged);
        }
        match state {
            Some(FriendState::Friend) => {
                let _ = tx.send(Wire::FriendAccept);
                self.flush(&peer, &sess);
                let _ = self.inner.store.touch_seen(&peer);
                self.emit(Event::Presence { peer, online: true });
            }
            Some(FriendState::Outgoing) => {
                let _ = tx.send(Wire::FriendRequest);
            }
            _ => {}
        }

        // streams de arquivo
        {
            let n = self.clone();
            let conn = conn.clone();
            tokio::spawn(async move {
                while let Ok((send, mut recv)) = conn.accept_bi().await {
                    if let Ok(STREAM_FILE) = recv.read_u8().await {
                        let n = n.clone();
                        tokio::spawn(async move {
                            if let Err(e) = n.serve_file(peer, send, recv).await {
                                debug!("envio de arquivo falhou: {e:#}");
                            }
                        });
                    }
                }
            });
        }

        // leitor
        let res = async {
            loop {
                // Desconhecido sem pedido de amizade: não fica pendurado.
                let known = self.friend(&peer).is_some();
                let frame = if known {
                    read_frame::<Wire>(&mut recv).await?
                } else {
                    match tokio::time::timeout(Duration::from_secs(20), read_frame::<Wire>(&mut recv)).await {
                        Ok(f) => f?,
                        Err(_) => None,
                    }
                };
                let Some(w) = frame else { break };
                self.handle(peer, &their_nick, &their_avatar, their_code.as_deref(), w, &sess);
            }
            anyhow::Ok(())
        }
        .await;

        let removed = {
            let mut map = self.inner.sessions.lock().unwrap();
            if map.get(&peer).is_some_and(|s| s.conn.stable_id() == conn.stable_id()) {
                map.remove(&peer);
                true
            } else {
                false
            }
        };
        conn.close(0u32.into(), b"fim");
        if removed {
            let _ = self.inner.store.touch_seen(&peer);
            self.emit(Event::Presence { peer, online: false });
            // tenta de novo logo (pode ter sido só troca de rede)
            self.inner
                .backoff
                .lock()
                .unwrap()
                .insert(peer, (Instant::now() + Duration::from_secs(2), Duration::from_secs(5)));
        }
        res
    }

    fn flush(&self, peer: &EndpointId, s: &Session) {
        for m in self.inner.store.pending_for(peer).unwrap_or_default() {
            let w = if m.deleted {
                Wire::Delete { id: m.id }
            } else {
                Wire::Dm { id: m.id, ts: m.ts, body: m.body, file: m.file }
            };
            let _ = s.tx.send(w);
        }
    }

    fn handle(&self, peer: EndpointId, nick: &str, avatar: &[u8], code: Option<&str>, w: Wire, s: &Session) {
        let st = &self.inner.store;
        let state = self.friend(&peer).map(|f| f.state);
        match w {
            Wire::Hello { .. } => {}
            Wire::FriendRequest => match state {
                None => {
                    let _ = st.upsert_friend(&peer, nick, FriendState::Incoming, code);
                    let _ = st.set_friend_profile(&peer, nick, avatar);
                    self.emit(Event::FriendsChanged);
                    self.emit(Event::Notice(format!("{nick} quer ser seu amigo")));
                }
                Some(FriendState::Outgoing) => {
                    // os dois se adicionaram
                    let _ = st.set_friend_state(&peer, FriendState::Friend);
                    let _ = s.tx.send(Wire::FriendAccept);
                    self.became_friend(peer, nick, s);
                }
                Some(FriendState::Friend) => {
                    let _ = s.tx.send(Wire::FriendAccept);
                }
                Some(FriendState::Incoming) => {}
            },
            Wire::FriendAccept => match state {
                Some(FriendState::Outgoing) => {
                    let _ = st.set_friend_state(&peer, FriendState::Friend);
                    self.became_friend(peer, nick, s);
                }
                None => {
                    let _ = s.tx.send(Wire::FriendRemove);
                }
                _ => {}
            },
            Wire::FriendRemove => {
                if state.is_some() {
                    let _ = st.remove_friend(&peer);
                    self.emit(Event::FriendsChanged);
                    self.emit(Event::Presence { peer, online: false });
                }
                s.conn.close(0u32.into(), b"removido");
            }
            Wire::Profile { nick, avatar } => {
                if state.is_some() {
                    let nick: String = nick.chars().take(32).collect();
                    let _ = st.set_friend_profile(&peer, &nick, &avatar);
                    self.emit(Event::FriendsChanged);
                }
            }
            Wire::Dm { id, ts, body, file } => {
                if state != Some(FriendState::Friend) {
                    return;
                }
                let m = Message {
                    id,
                    peer,
                    outgoing: false,
                    ts,
                    body: body.chars().take(8000).collect(),
                    file: file.clone(),
                    file_path: None,
                    status: MsgStatus::Delivered,
                    deleted: false,
                };
                if st.insert_message(&m).unwrap_or(false) {
                    let _ = st.add_unread(&peer);
                    self.emit(Event::Message { peer, id, new: true });
                    self.emit(Event::FriendsChanged);
                    if let Some(f) = file
                        && is_image(&f.name)
                        && f.size <= AUTO_DOWNLOAD_IMAGE
                    {
                        let n = self.clone();
                        let dir = self.inner.cfg.data_dir.join("media");
                        tokio::spawn(async move {
                            if let Err(e) = n.download(id, dir).await {
                                debug!("auto-download falhou: {e:#}");
                            }
                        });
                    }
                }
                let _ = s.tx.send(Wire::Ack { id });
            }
            Wire::Ack { id } => {
                if let Some(m) = self.message(&id)
                    && m.peer == peer
                    && m.outgoing
                {
                    let _ = st.set_delivered(&id);
                    self.emit(Event::Message { peer, id, new: false });
                }
            }
            Wire::Delete { id } => {
                if let Some(m) = self.message(&id)
                    && m.peer == peer
                    && !m.outgoing
                {
                    if let Some(p) = &m.file_path
                        && Path::new(p).starts_with(self.inner.cfg.data_dir.join("media"))
                    {
                        let _ = std::fs::remove_file(p);
                    }
                    let _ = st.mark_deleted(&id);
                    self.emit(Event::Message { peer, id, new: false });
                }
                let _ = s.tx.send(Wire::Ack { id });
            }
            Wire::Typing => {
                if state == Some(FriendState::Friend) {
                    self.emit(Event::Typing { peer });
                }
            }
        }
    }

    fn became_friend(&self, peer: EndpointId, nick: &str, s: &Session) {
        self.emit(Event::FriendsChanged);
        self.emit(Event::Notice(format!("Agora você e {nick} são amigos")));
        self.flush(&peer, s);
        self.emit(Event::Presence { peer, online: true });
    }

    // ---------- arquivos ----------

    async fn serve_file(&self, peer: EndpointId, mut send: SendStream, mut recv: RecvStream) -> Result<()> {
        let req: FileRequest = read_frame(&mut recv).await?.context("pedido vazio")?;
        let m = self.message(&req.id).context("arquivo desconhecido")?;
        if m.peer != peer || !m.outgoing || m.deleted {
            bail!("sem permissão");
        }
        let path = m.file_path.context("sem caminho")?;
        let mut f = tokio::fs::File::open(&path).await?;
        let len = f.metadata().await?.len();
        send.write_u64(len).await?;
        if req.offset > 0 {
            use tokio::io::AsyncSeekExt;
            f.seek(std::io::SeekFrom::Start(req.offset.min(len))).await?;
        }
        tokio::io::copy(&mut f, &mut send).await?;
        send.finish()?;
        let _ = send.stopped().await;
        Ok(())
    }

    async fn download(&self, id: MsgId, dir: PathBuf) -> Result<()> {
        if !self.inner.transfers.lock().unwrap().insert(id) {
            return Ok(());
        }
        let res = self.download_inner(id, dir).await;
        self.inner.transfers.lock().unwrap().remove(&id);
        if let Some(m) = self.message(&id) {
            self.emit(Event::Message { peer: m.peer, id, new: false });
        }
        res
    }

    async fn download_inner(&self, id: MsgId, dir: PathBuf) -> Result<()> {
        let m = self.message(&id).context("mensagem não existe")?;
        let meta = m.file.clone().context("sem arquivo")?;
        let s = self.session(&m.peer).context("o amigo está offline")?;
        let (mut send, mut recv) = s.conn.open_bi().await?;
        send.write_u8(STREAM_FILE).await?;
        write_frame(&mut send, &FileRequest { id, offset: 0 }).await?;
        send.finish()?;
        let total = recv.read_u64().await?;
        if total != meta.size {
            bail!("tamanho diferente do anunciado");
        }
        tokio::fs::create_dir_all(&dir).await?;
        let dest = if dir.ends_with("media") {
            dir.join(format!("{}-{}", hex::encode(&id[..6]), sanitize(&meta.name)))
        } else {
            unique_path(&dir, &meta.name)
        };
        let part = dest.with_extension(format!(
            "{}part",
            dest.extension().map(|e| format!("{}.", e.to_string_lossy())).unwrap_or_default()
        ));
        let mut out = tokio::fs::File::create(&part).await?;
        let mut h = blake3::Hasher::new();
        let mut buf = vec![0u8; 256 * 1024];
        let mut done = 0u64;
        let mut last = Instant::now();
        while let Some(n) = recv.read(&mut buf).await? {
            h.update(&buf[..n]);
            out.write_all(&buf[..n]).await?;
            done += n as u64;
            if last.elapsed() > Duration::from_millis(200) {
                last = Instant::now();
                self.emit(Event::FileProgress { id, done, total });
            }
        }
        out.flush().await?;
        drop(out);
        if done != total || *h.finalize().as_bytes() != meta.hash {
            let _ = tokio::fs::remove_file(&part).await;
            bail!("arquivo chegou corrompido");
        }
        tokio::fs::rename(&part, &dest).await?;
        self.inner.store.set_file_path(&id, &dest.to_string_lossy())?;
        if !dir.ends_with("media") {
            self.emit(Event::FileSaved { id, path: dest });
        }
        Ok(())
    }
}

trait HasherExt {
    fn update_mmap_rayon_free(&mut self, p: &Path) -> std::io::Result<()>;
}

impl HasherExt for blake3::Hasher {
    fn update_mmap_rayon_free(&mut self, p: &Path) -> std::io::Result<()> {
        use std::io::Read;
        let mut f = std::fs::File::open(p)?;
        let mut buf = vec![0u8; 1 << 20];
        loop {
            let n = f.read(&mut buf)?;
            if n == 0 {
                return Ok(());
            }
            self.update(&buf[..n]);
        }
    }
}

pub fn is_image(name: &str) -> bool {
    let l = name.to_ascii_lowercase();
    [".png", ".jpg", ".jpeg", ".gif", ".webp", ".bmp"].iter().any(|e| l.ends_with(e))
}

fn is_link_local(ip: &std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(v4) => v4.is_link_local(),
        std::net::IpAddr::V6(v6) => (v6.segments()[0] & 0xffc0) == 0xfe80,
    }
}

/// Nome de arquivo seguro em qualquer sistema.
pub fn sanitize(name: &str) -> String {
    let base = Path::new(name)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let s: String = base
        .chars()
        .map(|c| if c.is_control() || "<>:\"/\\|?*".contains(c) { '_' } else { c })
        .collect();
    let s = s.trim().trim_matches('.').to_string();
    let s: String = s.chars().take(150).collect();
    if s.is_empty() { "arquivo".into() } else { s }
}

fn unique_path(dir: &Path, name: &str) -> PathBuf {
    let name = sanitize(name);
    let p = dir.join(&name);
    if !p.exists() {
        return p;
    }
    let (stem, ext) = match name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s.to_string(), format!(".{e}")),
        _ => (name.clone(), String::new()),
    };
    for i in 2.. {
        let p = dir.join(format!("{stem} ({i}){ext}"));
        if !p.exists() {
            return p;
        }
    }
    unreachable!()
}

/// Lê uma imagem qualquer e devolve um avatar PNG 128×128 (recorte central).
pub fn make_avatar(path: &Path) -> Result<Vec<u8>> {
    let img = image::open(path).with_context(|| format!("abrindo {}", path.display()))?;
    let (w, h) = (img.width(), img.height());
    let side = w.min(h);
    let img = img.crop_imm((w - side) / 2, (h - side) / 2, side, side);
    let img = img.resize_exact(128, 128, image::imageops::FilterType::Lanczos3);
    let mut out = std::io::Cursor::new(Vec::new());
    img.write_to(&mut out, image::ImageFormat::Png)?;
    Ok(out.into_inner())
}
