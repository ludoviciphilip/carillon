//! O nó Carillon: identidade, conexões com amigos, mensagens e arquivos.
//!
//! Contas x aparelhos: amigos, mensagens e presença são por **conta**
//! (`UserId`, chave pública da mestra). Conexões são por **aparelho**
//! (`DeviceId`, a chave do iroh). Cada Hello traz o certificado que liga os
//! dois, assinado pela mestra.

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow, bail, ensure};
use iroh::{
    Endpoint, EndpointAddr, EndpointId, RelayMode, SecretKey, TransportAddr,
    endpoint::{RecvStream, SendStream, presets},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    sync::mpsc,
};
use tracing::{debug, info};

use crate::{
    backup,
    code::Invite,
    identity::{self, Account, DeviceCert, DeviceId, Revocation, UserId},
    proto::{
        self, ALPN, FileMeta, FileRequest, HistItem, MsgId, PROTO_VERSION, STREAM_CONTROL, STREAM_FILE, Wire,
        read_frame, write_frame,
    },
    store::{Friend, FriendState, Message, MsgStatus, Store, now_ms},
};

#[path = "node_guild.rs"]
mod node_guild;
#[path = "node_relay.rs"]
mod node_relay;
#[path = "node_voice.rs"]
mod node_voice;
pub use node_voice::{Participant, Room, VoiceSink, VoiceState};
#[path = "node_screen.rs"]
mod node_screen;
#[path = "node_party.rs"]
mod node_party;
pub use node_screen::{Live, MediaKind, ScreenInfo, ScreenSink, SendReport};
pub use node_party::{PARTY_QUEUE_MAX, Party, PartyItem, PartyKind, PartyState, PartyVideo};

/// Imagens até este tamanho são baixadas sozinhas para aparecer no chat.
pub const AUTO_DOWNLOAD_IMAGE: u64 = 12 * 1024 * 1024;
/// Quantas mensagens um aparelho novo recebe de histórico.
pub const HISTORY_LIMIT: u32 = 2000;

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
    /// `peer` é sempre a conta (não o aparelho).
    Presence { peer: UserId, online: bool },
    /// Mensagem nova ou alterada (status, apagada, arquivo baixado).
    Message { peer: UserId, id: MsgId, new: bool },
    /// Histórico recuperado de um amigo.
    History { peer: UserId, count: usize },
    Typing { peer: UserId },
    FileProgress { id: MsgId, done: u64, total: u64 },
    FileSaved { id: MsgId, path: PathBuf },
    /// Conta criada/restaurada ou certificado renovado.
    Account,
    /// Algo suspeito (cópia do aparelho, aparelho revogado...).
    Security(String),
    Notice(String),
    /// Guilda criada/alterada (canais, cargos, membros...).
    Guild { id: crate::guild::GuildId },
    GuildMessage { guild: crate::guild::GuildId, channel: crate::guild::ChannelId, id: MsgId, new: bool },
    GuildTyping { guild: crate::guild::GuildId, channel: crate::guild::ChannelId, user: UserId },
    /// Resultado de `join_guild`: (guilda, nome) ou motivo.
    Joined(Result<(crate::guild::GuildId, String), String>),
    /// Chegou a prévia de uma guilda (ver `Node::guild_preview`).
    GuildPreview(crate::guild::GuildId),
    /// Saí da guilda (expulso, banido, dissolvida; `reason` vazio = saí eu).
    GuildGone { id: crate::guild::GuildId, name: String, reason: String },
    /// Alguém entrou/saiu de sala de voz, mudo, chamada tocando...
    Voice,
    /// Recusaram a chamada direta que eu fiz.
    CallDeclined { user: UserId },
    /// Alguém começou/parou de transmitir a tela, entrou/saiu da plateia...
    Screen,
    /// Mudou o que está passando no "assistir junto" da minha sala.
    Party,
}

#[derive(Clone)]
struct Session {
    /// Conexão direta ou túnel por um relay de guilda.
    conn: crate::link::Link,
    tx: mpsc::UnboundedSender<Wire>,
    initiator: EndpointId,
    since: Instant,
    user: UserId,
    device: DeviceId,
    nonce: u64,
    issued_at: i64,
}

impl Session {
    fn alive(&self) -> bool {
        self.conn.alive() && !self.tx.is_closed()
    }
}

struct Inner {
    ep: Endpoint,
    key: SecretKey,
    guilds: Mutex<HashMap<crate::guild::GuildId, Arc<crate::guild::GuildState>>>,
    joins: Mutex<HashMap<crate::guild::GuildId, node_guild::PendingJoin>>,
    /// Túneis e pares do modo relay das guildas.
    relay: Mutex<node_relay::RelayState>,
    /// Prévias de convites vistos no chat (cartão com ícone, descrição, botão Entrar).
    previews: Mutex<HashMap<crate::guild::GuildId, node_guild::PreviewJob>>,
    /// Aparelhos de fora que apresentaram convite válido.
    guests: Mutex<HashMap<DeviceId, HashSet<crate::guild::GuildId>>>,
    gtyping_sent: Mutex<HashMap<(crate::guild::GuildId, crate::guild::ChannelId), Instant>>,
    voice_me: Mutex<VoiceState>,
    voice_peers: Mutex<HashMap<DeviceId, (UserId, VoiceState)>>,
    voice_sink: Mutex<Option<VoiceSink>>,
    media: Mutex<node_screen::Media>,
    party: Mutex<node_party::PartyStore>,
    /// Para tarefas disparadas de threads fora do tokio (codificador de tela).
    rt: tokio::runtime::Handle,
    store: Store,
    cfg: Config,
    no_relay: bool,
    /// Esconder o IP está valendo nesta execução.
    hide_ip_on: bool,
    key_store: crate::dbkey::KeyStore,
    nonce: u64,
    account: Mutex<Option<Account>>,
    me: Mutex<(String, Vec<u8>)>,
    /// Por aparelho.
    sessions: Mutex<HashMap<DeviceId, Session>>,
    dialing: Mutex<HashSet<DeviceId>>,
    backoff: Mutex<HashMap<DeviceId, (Instant, Duration)>>,
    clones: Mutex<HashMap<DeviceId, Vec<Instant>>>,
    transfers: Mutex<HashSet<MsgId>>,
    closed: std::sync::atomic::AtomicBool,
    typing_sent: Mutex<HashMap<UserId, Instant>>,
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
        backup::apply_pending_import(&cfg.data_dir)?;
        std::fs::create_dir_all(cfg.data_dir.join("media"))?;
        // o chaveiro do sistema só na instalação normal (testes e pastas customizadas: arquivo)
        let os_keyring = std::env::var_os("CARILLON_DATA_DIR").is_none()
            && dirs::data_dir().is_some_and(|d| d.join("Carillon") == cfg.data_dir);
        let (db_key, key_store) = crate::dbkey::load_or_create(&cfg.data_dir, os_keyring).await?;
        let store = Store::open(&cfg.data_dir.join("carillon.db"), &db_key)?;
        drop(db_key);
        info!(chave = key_store.label(), "banco local cifrado");
        let key = load_or_create_key(&cfg.data_dir.join("identity.key"))?;
        let account = Account::load(&cfg.data_dir.join("account.bin"), &key.public())?;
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
        // esconder o IP: sem transporte direto, tudo passa pelo relay (amigos e membros das
        // guildas só veem o relay). Não combina com o modo sem relay.
        let hide_ip = !no_relay
            && std::env::var("CARILLON_HIDE_IP")
                .ok()
                .map(|v| v == "1")
                .unwrap_or_else(|| store.kv_get("hide_ip").ok().flatten().is_some_and(|v| v == [1]));
        // UPnP/NAT-PMP pede ao roteador para abrir a porta: só se a pessoa ligar
        let upnp = store.kv_get("upnp").ok().flatten().is_some_and(|v| v == [1]);
        let builder = |no_relay: bool| {
            let b = if no_relay {
                Endpoint::builder(presets::Minimal).relay_mode(RelayMode::Disabled)
            } else {
                Endpoint::builder(presets::N0)
            };
            b.portmapper_config(if upnp { iroh::endpoint::PortmapperConfig::default() } else { iroh::endpoint::PortmapperConfig::Disabled })
        };
        info!(no_relay, hide_ip, upnp, "rede");
        let device_key = key.clone();
        let mut bound = None;
        if hide_ip {
            candidates.clear();
            bound = Some(builder(false).secret_key(key.clone()).alpns(vec![ALPN.to_vec()]).clear_ip_transports().bind().await?);
        }
        for port in candidates {
            let b = builder(no_relay)
                .secret_key(key.clone())
                .alpns(vec![ALPN.to_vec()])
                .clear_ip_transports()
                .bind_addr(std::net::SocketAddr::from(([0, 0, 0, 0], port)))?
                .bind_addr(std::net::SocketAddr::from((std::net::Ipv6Addr::UNSPECIFIED, port)))?;
            match b.bind().await {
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
            None => builder(no_relay).secret_key(key).alpns(vec![ALPN.to_vec()]).bind().await?,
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
                key: device_key,
                guilds: Default::default(),
                joins: Default::default(),
                relay: Default::default(),
                previews: Default::default(),
                guests: Default::default(),
                gtyping_sent: Default::default(),
                voice_me: Default::default(),
                voice_peers: Default::default(),
                voice_sink: Default::default(),
                media: Default::default(),
                party: Default::default(),
                rt: tokio::runtime::Handle::current(),
                store,
                cfg,
                no_relay,
                hide_ip_on: hide_ip,
                key_store,
                nonce: rand::random(),
                account: Mutex::new(account),
                me: Mutex::new((nick, avatar)),
                sessions: Default::default(),
                dialing: Default::default(),
                backoff: Default::default(),
                clones: Default::default(),
                transfers: Default::default(),
                closed: Default::default(),
                typing_sent: Default::default(),
                events: tx,
            }),
        };
        info!(device = %node.id(), user = ?node.user_id().map(|u| u.fmt_short().to_string()), no_relay, "nó iniciado");

        if !no_relay {
            let n = node.clone();
            tokio::spawn(async move {
                let ok = tokio::time::timeout(Duration::from_secs(15), n.inner.ep.online()).await.is_ok();
                n.emit(Event::Network { relay: ok });
            });
        } else {
            node.emit(Event::Network { relay: false });
        }
        {
            let n = node.clone();
            tokio::spawn(async move { n.accept_loop().await });
        }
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

    // ---------- identidade ----------

    /// ID deste aparelho (chave do iroh).
    pub fn id(&self) -> DeviceId {
        self.inner.ep.id()
    }

    /// ID da conta (não muda nunca, nem trocando de PC).
    pub fn user_id(&self) -> Option<UserId> {
        self.inner.account.lock().unwrap().as_ref().map(|a| a.user())
    }

    pub fn has_account(&self) -> bool {
        self.inner.account.lock().unwrap().is_some()
    }

    /// (nome, emitido em) do certificado deste aparelho.
    pub fn device_info(&self) -> Option<(String, i64)> {
        self.inner.account.lock().unwrap().as_ref().map(|a| (a.cert.name.clone(), a.cert.issued_at))
    }

    /// Cria a conta (frase nova) ou entra numa existente (frase anotada).
    /// `revoke_others`: invalida todos os aparelhos anteriores da conta.
    pub fn create_account(&self, phrase: &str, revoke_others: bool) -> Result<()> {
        let master = identity::master_from_phrase(phrase)?;
        let user = master.public();
        let mut acc = self.inner.account.lock().unwrap();
        if let Some(a) = acc.as_ref() {
            ensure!(a.user() == user, "esta frase é de outra conta");
        }
        let now = now_ms();
        let cert = DeviceCert::issue(&master, &self.id(), &identity::device_name(), now);
        let revocation = if revoke_others {
            Some(Revocation::issue(&master, now))
        } else {
            acc.as_ref().and_then(|a| a.revocation.clone())
        };
        let account = Account { cert: cert.clone(), revocation: revocation.clone() };
        account.save(&self.inner.cfg.data_dir.join("account.bin"))?;
        *acc = Some(account);
        drop(acc);
        drop(master);
        // quem já está conectado recebe o certificado novo
        self.broadcast_all(Wire::Identity { cert, revocation });
        self.emit(Event::Account);
        self.emit(Event::FriendsChanged);
        info!(user = %user.fmt_short(), revoke_others, "conta ativa neste aparelho");
        Ok(())
    }

    /// A frase é desta conta?
    pub fn check_phrase(&self, phrase: &str) -> Result<()> {
        let master = identity::master_from_phrase(phrase)?;
        ensure!(Some(master.public()) == self.user_id(), "esta frase é de outra conta");
        Ok(())
    }

    /// Expulsa todos os outros aparelhos da conta (perdidos, roubados, clonados).
    /// Os seus de verdade voltam digitando a frase neles.
    pub fn revoke_other_devices(&self, phrase: &str) -> Result<()> {
        self.check_phrase(phrase)?;
        self.create_account(phrase, true)
    }

    pub async fn export_backup(&self, dest: &Path, password: &str) -> Result<()> {
        let tmp = self.inner.cfg.data_dir.join("backup-snapshot.db");
        self.inner.store.snapshot(&tmp)?;
        let res = backup::export(&self.inner.cfg.data_dir, &tmp, dest, password).await;
        let _ = std::fs::remove_file(&tmp);
        res
    }

    // ---------- consultas (síncronas, rápidas) ----------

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

    /// Código de amizade atual (muda se os endereços mudarem; a conta não muda).
    pub fn my_code(&self) -> String {
        let addr = self.inner.ep.addr();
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
        let addr = EndpointAddr::from_parts(addr.id, keep);
        Invite { addr, user: self.user_id(), nick: self.me().0 }.encode()
    }

    pub fn friends(&self) -> Vec<Friend> {
        self.inner.store.friends().unwrap_or_default()
    }

    pub fn friend(&self, id: &UserId) -> Option<Friend> {
        self.inner.store.friend(id).ok().flatten()
    }

    /// Aparelhos conhecidos de um amigo: (nome, online).
    pub fn friend_devices(&self, user: &UserId) -> Vec<(String, bool)> {
        let sessions = self.inner.sessions.lock().unwrap();
        self.inner
            .store
            .devices_of(user)
            .unwrap_or_default()
            .into_iter()
            .map(|d| {
                let online = sessions.get(&d.device).is_some_and(|s| s.alive());
                (if d.name.is_empty() { "aparelho".into() } else { d.name }, online)
            })
            .collect()
    }

    pub fn messages(&self, peer: &UserId, limit: usize) -> Vec<Message> {
        self.inner.store.messages(peer, limit).unwrap_or_default()
    }

    pub fn message(&self, id: &MsgId) -> Option<Message> {
        self.inner.store.message(id).ok().flatten()
    }

    pub fn is_online(&self, user: &UserId) -> bool {
        !self.sessions_of(user).is_empty()
    }

    /// Caminho atual com o amigo (aparelho mais recente): (direto?, RTT).
    pub fn path_info(&self, user: &UserId) -> Option<(bool, Duration)> {
        let s = self.sessions_of(user).into_iter().max_by_key(|s| s.since)?;
        Some((s.conn.is_ip(), s.conn.rtt()?))
    }

    /// IPs (caminhos diretos) que conheço de um contato. Para testes e diagnóstico.
    pub fn remote_ips(&self, user: &UserId) -> Vec<String> {
        self.sessions_of(user)
            .into_iter()
            .flat_map(|s| s.conn.remote_ips())
            .collect()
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
        self.broadcast_all(Wire::Profile { nick, avatar });
        self.guild_profile_changed();
        Ok(())
    }

    /// Já passou pela tela de boas-vindas?
    pub fn onboarded(&self) -> bool {
        self.inner.store.kv_get("onboarded").ok().flatten().is_some()
    }

    pub fn set_onboarded(&self) -> Result<()> {
        self.inner.store.kv_set("onboarded", &[1])
    }

    /// Preferência de texto do app (ex.: microfone escolhido).
    pub fn setting(&self, key: &str) -> Option<String> {
        self.inner.store.kv_get(&format!("set.{key}")).ok().flatten().map(|v| String::from_utf8_lossy(&v).into_owned())
    }

    pub fn set_setting(&self, key: &str, v: Option<&str>) -> Result<()> {
        self.inner.store.kv_set(&format!("set.{key}"), v.unwrap_or("").as_bytes())
    }

    /// Preferência booleana genérica do app (ex.: `auto_update`).
    pub fn flag(&self, key: &str, default: bool) -> bool {
        match self.inner.store.kv_get(&format!("flag.{key}")).ok().flatten() {
            Some(v) => v == [1],
            None => default,
        }
    }

    pub fn set_flag(&self, key: &str, v: bool) -> Result<()> {
        self.inner.store.kv_set(&format!("flag.{key}"), &[v as u8])
    }

    pub fn set_no_relay(&self, v: bool) -> Result<()> {
        self.inner.store.kv_set("no_relay", &[v as u8])
    }

    /// Esconder o IP está ativo agora (o salvo pode ser outro até reiniciar).
    pub fn hide_ip_active(&self) -> bool {
        self.inner.hide_ip_on
    }

    /// Onde está a chave do banco local cifrado.
    pub fn db_key_store(&self) -> crate::dbkey::KeyStore {
        self.inner.key_store
    }

    /// Esconder o IP (tudo pelo relay). Vale depois de reiniciar.
    pub fn hide_ip(&self) -> bool {
        self.inner.store.kv_get("hide_ip").ok().flatten().is_some_and(|v| v == [1])
    }

    pub fn set_hide_ip(&self, v: bool) -> Result<()> {
        self.inner.store.kv_set("hide_ip", &[v as u8])
    }

    /// Pedir ao roteador para abrir a porta (UPnP/NAT-PMP/PCP). Vale depois de reiniciar.
    pub fn upnp(&self) -> bool {
        self.inner.store.kv_get("upnp").ok().flatten().is_some_and(|v| v == [1])
    }

    pub fn set_upnp(&self, v: bool) -> Result<()> {
        self.inner.store.kv_set("upnp", &[v as u8])
    }

    /// Devolve a frase para mostrar na tela.
    pub fn add_friend(&self, code: &str) -> Result<String> {
        ensure!(self.has_account(), "crie sua conta antes de adicionar amigos");
        let inv = Invite::decode(code)?;
        let device = inv.addr.id;
        if device == self.id() {
            bail!("esse é o seu próprio código");
        }
        let Some(user) = inv.user else {
            bail!("esse código é de uma versão antiga do Carillon: peça para atualizar e mandar o código de novo");
        };
        if Some(user) == self.user_id() {
            bail!("esse código é de outro aparelho seu (sincronizar aparelhos chega numa próxima versão)");
        }
        let st = &self.inner.store;
        let code = code.trim();
        if let Some(f) = self.friend(&user) {
            let new_device = st.upsert_device(&device, Some(&user), None, Some(code), None)?;
            self.dial_device_soon(device);
            return match f.state {
                FriendState::Friend if new_device => {
                    Ok(format!("{} já é seu amigo; esse aparelho novo dele foi adicionado.", f.nick))
                }
                FriendState::Friend => bail!("{} já é seu amigo", f.nick),
                FriendState::Outgoing => bail!("o pedido para {} já foi enviado", f.nick),
                FriendState::Incoming => {
                    self.accept_friend(&user)?;
                    Ok(format!("Agora você e {} são amigos.", f.nick))
                }
            };
        }
        st.upsert_friend(&user, &inv.nick, FriendState::Outgoing, Some(code))?;
        st.upsert_device(&device, Some(&user), None, Some(code), None)?;
        self.emit(Event::FriendsChanged);
        let sessions = self.sessions_of(&user);
        if sessions.is_empty() {
            self.dial_device_soon(device);
        }
        for s in sessions {
            let _ = s.tx.send(Wire::FriendRequest);
        }
        Ok(format!(
            "Pedido enviado para {nick}. Assim que {nick} aceitar, vocês podem conversar.",
            nick = inv.nick
        ))
    }

    pub fn accept_friend(&self, id: &UserId) -> Result<()> {
        self.inner.store.set_friend_state(id, FriendState::Friend)?;
        self.emit(Event::FriendsChanged);
        let sessions = self.sessions_of(id);
        if sessions.is_empty() {
            self.dial_user(id);
        }
        for s in &sessions {
            let _ = s.tx.send(Wire::FriendAccept);
            self.flush(s);
        }
        if !sessions.is_empty() {
            self.emit(Event::Presence { peer: *id, online: true });
        }
        Ok(())
    }

    /// Recusa pedido ou desfaz amizade. O histórico de mensagens fica.
    pub fn remove_friend(&self, id: &UserId) -> Result<()> {
        self.inner.store.remove_friend(id)?;
        self.emit(Event::FriendsChanged);
        for s in self.sessions_of(id) {
            let _ = s.tx.send(Wire::FriendRemove);
            let conn = s.conn.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(500)).await;
                conn.close(0, b"removido");
            });
        }
        Ok(())
    }

    pub fn mark_read(&self, peer: &UserId) {
        if self.friend(peer).is_some_and(|f| f.unread > 0) {
            let _ = self.inner.store.clear_unread(peer);
            self.emit(Event::FriendsChanged);
        }
    }

    pub fn send_text(&self, peer: &UserId, body: &str) -> Result<MsgId> {
        let body = body.trim();
        if body.is_empty() {
            bail!("mensagem vazia");
        }
        self.send(peer, body.to_string(), None, None, None)
    }

    /// Responde a uma mensagem da conversa.
    pub fn send_reply(&self, peer: &UserId, body: &str, reply: MsgId) -> Result<MsgId> {
        let body = body.trim();
        if body.is_empty() {
            bail!("mensagem vazia");
        }
        self.send(peer, body.to_string(), None, None, Some(reply))
    }

    /// Calcula o hash (pode demorar em arquivos grandes) e envia a oferta.
    pub async fn send_file(&self, peer: &UserId, path: PathBuf, caption: &str) -> Result<MsgId> {
        let meta = file_meta(path.clone()).await?;
        self.send(peer, caption.trim().to_string(), Some(meta), Some(path.to_string_lossy().into_owned()), None)
    }

    fn send(&self, peer: &UserId, body: String, file: Option<FileMeta>, file_path: Option<String>, reply: Option<MsgId>) -> Result<MsgId> {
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
            reply,
        };
        let st = &self.inner.store;
        st.insert_message(&m)?;
        let devices: Vec<DeviceId> = st.devices_of(peer)?.into_iter().map(|d| d.device).collect();
        st.add_delivery(&m.id, &devices)?;
        self.emit(Event::Message { peer: *peer, id: m.id, new: true });
        self.emit(Event::FriendsChanged);
        let sessions = self.sessions_of(peer);
        if sessions.is_empty() {
            self.dial_user(peer);
        }
        for s in sessions {
            let _ = s.tx.send(Wire::Dm { id: m.id, ts: m.ts, body: m.body.clone(), file: m.file.clone() });
            if let Some(r) = m.reply {
                let _ = s.tx.send(Wire::DmReply { id: m.id, reply: r });
            }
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
        for s in self.sessions_of(&m.peer) {
            let _ = s.tx.send(Wire::Delete { id: *id });
        }
        Ok(())
    }

    pub fn typing(&self, peer: &UserId) {
        let mut t = self.inner.typing_sent.lock().unwrap();
        if t.get(peer).is_some_and(|i| i.elapsed() < Duration::from_secs(3)) {
            return;
        }
        t.insert(*peer, Instant::now());
        drop(t);
        for s in self.sessions_of(peer) {
            let _ = s.tx.send(Wire::Typing);
        }
    }

    /// Baixa (ou copia, se já estiver em cache) o arquivo para a pasta de downloads.
    pub fn save_file(&self, id: &MsgId) -> Result<()> {
        let (meta, file_path, outgoing) = if let Some(m) = self.message(id) {
            (m.file.clone(), m.file_path.clone(), m.outgoing)
        } else if let Some(m) = self.guild_message(id) {
            (m.file.clone(), m.file_path.clone(), Some(m.author) == self.user_id())
        } else {
            bail!("mensagem não existe")
        };
        let meta = meta.ok_or_else(|| anyhow!("sem arquivo"))?;
        if let Some(p) = &file_path
            && Path::new(p).exists()
        {
            if outgoing || Path::new(p).starts_with(&self.inner.cfg.downloads_dir) {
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

    fn sessions_of(&self, user: &UserId) -> Vec<Session> {
        self.inner
            .sessions
            .lock()
            .unwrap()
            .values()
            .filter(|s| s.user == *user && s.alive())
            .cloned()
            .collect()
    }

    fn broadcast_all(&self, w: Wire) {
        for s in self.inner.sessions.lock().unwrap().values() {
            let _ = s.tx.send(w.clone());
        }
    }

    fn dial_user(&self, user: &UserId) {
        for d in self.inner.store.devices_of(user).unwrap_or_default() {
            self.dial_device_soon(d.device);
        }
    }

    fn dial_device_soon(&self, device: DeviceId) {
        self.inner.backoff.lock().unwrap().remove(&device);
        let n = self.clone();
        tokio::spawn(async move { n.dial(device).await });
    }

    async fn dial(&self, device: DeviceId) {
        if !self.has_account() {
            return;
        }
        let live = self.inner.sessions.lock().unwrap().get(&device).is_some_and(|s| s.alive());
        if live || !self.inner.dialing.lock().unwrap().insert(device) {
            return;
        }
        let res = self.dial_inner(device).await;
        self.inner.dialing.lock().unwrap().remove(&device);
        let mut b = self.inner.backoff.lock().unwrap();
        match res {
            Ok(()) => {
                b.remove(&device);
            }
            Err(e) => {
                debug!(device = %device.fmt_short(), "falha ao conectar: {e:#}");
                let d = b.get(&device).map(|(_, d)| (*d * 2).min(Duration::from_secs(45)));
                let d = d.unwrap_or(Duration::from_secs(10));
                b.insert(device, (Instant::now() + d, d));
            }
        }
    }

    async fn dial_inner(&self, device: DeviceId) -> Result<()> {
        let mut addr = EndpointAddr::new(device);
        if let Some(code) = self.inner.store.device(&device)?.and_then(|d| d.code)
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
            if let Err(e) = n.run_session(crate::link::Link::Direct(conn), send, recv, me).await {
                debug!(device = %device.fmt_short(), "sessão terminou: {e:#}");
            }
        });
        Ok(())
    }

    async fn reconnect_loop(&self) {
        let mut tick = tokio::time::interval(Duration::from_secs(5));
        let mut n: u64 = 0;
        loop {
            tick.tick().await;
            n += 1;
            if n % 3 == 0 {
                self.guild_resync();
            }
            self.relay_tick();
            if self.inner.closed.load(std::sync::atomic::Ordering::SeqCst) {
                return;
            }
            if !self.has_account() {
                continue;
            }
            let now = Instant::now();
            let st = &self.inner.store;
            let mut targets: Vec<DeviceId> =
                st.unresolved_devices().unwrap_or_default().into_iter().map(|d| d.device).collect();
            for f in self.friends() {
                if f.state == FriendState::Incoming {
                    continue;
                }
                targets.extend(st.devices_of(&f.id).unwrap_or_default().into_iter().map(|d| d.device));
            }
            targets.extend(self.guild_dial_targets());
            self.expire_joins();
            targets.sort();
            targets.dedup();
            let live: HashSet<DeviceId> = self
                .inner
                .sessions
                .lock()
                .unwrap()
                .values()
                .filter(|s| s.alive())
                .map(|s| s.device)
                .collect();
            for d in targets {
                if live.contains(&d) {
                    continue;
                }
                let due = self.inner.backoff.lock().unwrap().get(&d).is_none_or(|(t, _)| *t <= now);
                if due {
                    let n = self.clone();
                    tokio::spawn(async move { n.dial(d).await });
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
                if !n.has_account() {
                    conn.close(3u32.into(), b"sem conta");
                    return;
                }
                let peer = conn.remote_id();
                let first = tokio::time::timeout(Duration::from_secs(15), conn.accept_bi()).await;
                let Ok(Ok((send, mut recv))) = first else {
                    conn.close(1u32.into(), b"sem controle");
                    return;
                };
                match recv.read_u8().await {
                    Ok(STREAM_CONTROL) => {
                        if let Err(e) = n.run_session(crate::link::Link::Direct(conn), send, recv, peer).await {
                            debug!(device = %peer.fmt_short(), "sessão terminou: {e:#}");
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
    ///
    /// Nonce diferente com a antiga ainda viva = outra *cópia* do mesmo
    /// aparelho. Uma vez acontece (app reaberto); várias seguidas é clone.
    fn register(&self, sess: &Session) -> bool {
        let device = sess.device;
        let mut map = self.inner.sessions.lock().unwrap();
        if let Some(old) = map.get(&device)
            && old.alive()
            && old.nonce != sess.nonce
        {
            let mut clones = self.inner.clones.lock().unwrap();
            let v = clones.entry(device).or_default();
            v.retain(|t| t.elapsed() < Duration::from_secs(120));
            v.push(Instant::now());
            if v.len() >= 3 {
                v.clear();
                let _ = old.tx.send(Wire::CloneWarning);
                let _ = sess.tx.send(Wire::CloneWarning);
                let nick = self.friend(&sess.user).map(|f| f.nick).unwrap_or_default();
                self.emit(Event::Security(format!(
                    "Duas cópias de um aparelho de {nick} estão online ao mesmo tempo. Pode ser uma conta clonada; avise {nick}."
                )));
            }
        }
        if let Some(old) = map.get(&device)
            && old.alive()
            && old.nonce == sess.nonce
            && old.since.elapsed() < Duration::from_secs(5)
        {
            let me = self.id();
            let pref = if me.as_bytes() < device.as_bytes() { me } else { device };
            if old.initiator == pref && sess.initiator != pref {
                return false;
            }
        }
        if let Some(old) = map.get(&device) {
            old.conn.close(2, b"substituida");
        }
        map.insert(device, sess.clone());
        true
    }

    async fn run_session<W, R>(&self, conn: crate::link::Link, mut send: W, mut recv: R, initiator: EndpointId) -> Result<()>
    where
        W: tokio::io::AsyncWrite + Unpin + Send + 'static,
        R: tokio::io::AsyncRead + Unpin + Send,
    {
        let device = conn.remote_id();
        let tunnel = conn.is_tunnel();
        let account = self.inner.account.lock().unwrap().clone().context("sem conta")?;
        let my_user = account.user();
        let (nick, avatar) = self.me();
        write_frame(
            &mut send,
            &Wire::Hello {
                version: PROTO_VERSION,
                nick,
                avatar,
                // pelo túnel o outro lado não pode saber meu IP
                code: if tunnel { self.my_private_code() } else { self.my_code() },
                cert: account.cert.clone(),
                revocation: account.revocation.clone(),
                nonce: self.inner.nonce,
            },
        )
        .await?;
        let hello = tokio::time::timeout(Duration::from_secs(15), read_frame::<Wire, _>(&mut recv))
            .await
            .map_err(|_| anyhow!("sem hello"))??;
        let Some(Wire::Hello {
            nick: their_nick,
            avatar: their_avatar,
            code: their_code,
            cert,
            revocation,
            nonce,
            ..
        }) = hello
        else {
            bail!("esperava hello");
        };

        // --- quem é: o certificado precisa ser deste aparelho e válido
        let (user, cert_dev) = cert.verify()?;
        ensure!(cert_dev == device, "certificado de outro aparelho");
        // pelo túnel não há TLS de ponta a ponta: o outro lado prova que tem a chave do
        // aparelho assinando um desafio novo (senão o relay poderia se passar por ele)
        if tunnel {
            let mine: [u8; 32] = rand::random();
            write_frame(&mut send, &Wire::TunnelChallenge { c: mine }).await?;
            let theirs = match tokio::time::timeout(Duration::from_secs(15), read_frame::<Wire, _>(&mut recv)).await {
                Ok(Ok(Some(Wire::TunnelChallenge { c }))) => c,
                _ => bail!("túnel sem desafio"),
            };
            let sig = self.inner.key.sign(&crate::link::auth_msg(&theirs, &self.id(), &device));
            write_frame(&mut send, &Wire::TunnelAuth { sig: sig.to_bytes().to_vec() }).await?;
            let ok = match tokio::time::timeout(Duration::from_secs(15), read_frame::<Wire, _>(&mut recv)).await {
                Ok(Ok(Some(Wire::TunnelAuth { sig }))) => <[u8; 64]>::try_from(sig.as_slice())
                    .ok()
                    .map(|b| iroh::Signature::from_bytes(&b))
                    .is_some_and(|sig| device.verify(&crate::link::auth_msg(&mine, &device, &self.id()), &sig).is_ok()),
                _ => false,
            };
            if !ok {
                conn.close(6, b"tunel sem prova");
                bail!("o aparelho do outro lado do túnel não provou quem é");
            }
        } else if !self.direct_allowed(&user, &device) {
            // só temos guildas no modo relay em comum: nada de conexão direta (IP)
            conn.close(7, b"use o relay");
            bail!("conexão direta recusada: guilda no modo relay");
        }
        if user == my_user {
            conn.close(4, b"mesma conta");
            bail!("outro aparelho da mesma conta (ainda sem sincronização)");
        }
        let st = &self.inner.store;
        if let Some(d) = st.device(&device)?
            && let Some(u) = d.user
            && u != user
        {
            conn.close(4, b"conta trocada");
            bail!("aparelho conhecido apareceu com outra conta");
        }
        // amizade antiga (fase 1, chave = aparelho) vira da conta
        if device != user && st.friend(&device)?.is_some() {
            st.migrate_peer(&device, &user)?;
            info!(user = %user.fmt_short(), "amizade migrada para a conta");
        }
        if let Some(r) = &revocation
            && r.verify().ok() == Some(user)
        {
            st.set_not_before(&user, r.not_before)?;
        }
        if cert.issued_at < st.not_before(&user)? {
            conn.close(5, b"aparelho revogado");
            let nick = self.friend(&user).map(|f| f.nick).unwrap_or_default();
            self.emit(Event::Security(format!(
                "Um aparelho revogado de {nick} tentou se conectar e foi recusado."
            )));
            bail!("aparelho revogado");
        }

        let their_code = Invite::decode(&their_code)
            .ok()
            .filter(|inv| inv.addr.id == device)
            .map(|_| their_code);
        let their_nick: String = their_nick.chars().take(32).collect();
        let their_avatar = if their_avatar.len() <= 256 * 1024 { their_avatar } else { Vec::new() };
        let state = self.friend(&user).map(|f| f.state);
        if state.is_some() || self.shares_guild(&user) || self.join_target(&device) {
            st.upsert_device(&device, Some(&user), Some(&cert.name), their_code.as_deref(), Some(cert.issued_at))?;
            st.touch_device(&device)?;
        } else {
            // desconhecido: não guarda nada até ele mandar um pedido
            st.remove_unresolved_device(&device)?;
        }

        let (tx, mut rx) = mpsc::unbounded_channel::<Wire>();
        let sess = Session {
            conn: conn.clone(),
            tx: tx.clone(),
            initiator,
            since: Instant::now(),
            user,
            device,
            nonce,
            issued_at: cert.issued_at,
        };
        if !self.register(&sess) {
            conn.close(2, b"duplicada");
            return Ok(());
        }
        // escritor
        tokio::spawn(async move {
            while let Some(w) = rx.recv().await {
                if write_frame(&mut send, &w).await.is_err() {
                    break;
                }
            }
            let _ = send.shutdown().await;
        });

        if state.is_some() {
            let _ = st.set_friend_profile(&user, &their_nick, &their_avatar);
            self.emit(Event::FriendsChanged);
        }
        match state {
            Some(FriendState::Friend) => {
                let _ = tx.send(Wire::FriendAccept);
                self.on_friend_session(&sess);
            }
            Some(FriendState::Outgoing) => {
                let _ = tx.send(Wire::FriendRequest);
            }
            _ => {}
        }
        self.guild_session_start(&sess);
        self.voice_session_start(&sess);
        self.screen_session_start(&sess);

        // streams de arquivo
        {
            let n = self.clone();
            let conn = conn.clone();
            tokio::spawn(async move {
                while let Ok((send, mut recv)) = conn.accept_bi().await {
                    match recv.read_u8().await {
                        Ok(STREAM_FILE) => {
                            let n = n.clone();
                            tokio::spawn(async move {
                                if let Err(e) = n.serve_file(user, send, recv).await {
                                    debug!("envio de arquivo falhou: {e:#}");
                                }
                            });
                        }
                        // túnel: no relay, repassa; no membro, entrega à sessão do túnel
                        Ok(crate::link::TO) => n.relay_bi(device, send, recv),
                        Ok(crate::link::FROM) => n.tunnel_bi(device, send, recv),
                        _ => {}
                    }
                }
            });
        }

        // leitor
        let ctx = PeerCtx { nick: their_nick, avatar: their_avatar, code: their_code };
        let res = async {
            loop {
                // Desconhecido sem pedido de amizade: não fica pendurado.
                let known = self.friend(&user).is_some()
                    || self.shares_guild(&user)
                    || self.join_target(&device)
                    || self.is_guest(&device);
                let frame = if known {
                    proto::read_raw(&mut recv).await?
                } else {
                    match tokio::time::timeout(Duration::from_secs(20), proto::read_raw(&mut recv)).await {
                        Ok(f) => f?,
                        Err(_) => None,
                    }
                };
                let Some(raw) = frame else { break };
                // quadro de uma versão mais nova: ignora em vez de derrubar
                match postcard::from_bytes::<Wire>(&raw) {
                    Ok(w) => self.handle(&ctx, w, &sess),
                    Err(e) => debug!("quadro desconhecido ignorado: {e}"),
                }
            }
            anyhow::Ok(())
        }
        .await;

        let removed = {
            let mut map = self.inner.sessions.lock().unwrap();
            if map.get(&device).is_some_and(|s| s.conn.stable_id() == conn.stable_id()) {
                map.remove(&device);
                true
            } else {
                false
            }
        };
        conn.close(0, b"fim");
        self.inner.guests.lock().unwrap().remove(&device);
        if removed {
            self.relay_session_end(&device);
            self.voice_session_end(&device);
            self.screen_session_end(&device);
            let _ = st.touch_seen(&user);
            let _ = st.touch_device(&device);
            if self.sessions_of(&user).is_empty() {
                self.emit(Event::Presence { peer: user, online: false });
            }
            // tenta de novo logo (pode ter sido só troca de rede)
            self.inner
                .backoff
                .lock()
                .unwrap()
                .insert(device, (Instant::now() + Duration::from_secs(2), Duration::from_secs(5)));
        }
        res
    }

    /// Sessão com amigo confirmado: entrega pendências e, se este aparelho
    /// ainda não tem conversa com ele, pede o histórico.
    fn on_friend_session(&self, s: &Session) {
        let st = &self.inner.store;
        self.flush(s);
        let _ = st.touch_seen(&s.user);
        if st.count_messages(&s.user).unwrap_or(1) == 0 {
            let _ = s.tx.send(Wire::HistoryRequest { limit: HISTORY_LIMIT });
        }
        self.emit(Event::Presence { peer: s.user, online: true });
    }

    fn flush(&self, s: &Session) {
        for m in self.inner.store.pending_for_device(&s.device).unwrap_or_default() {
            let w = if m.deleted {
                Wire::Delete { id: m.id }
            } else {
                Wire::Dm { id: m.id, ts: m.ts, body: m.body, file: m.file }
            };
            let _ = s.tx.send(w);
            if let (false, Some(r)) = (m.deleted, m.reply) {
                let _ = s.tx.send(Wire::DmReply { id: m.id, reply: r });
            }
        }
    }

    fn handle(&self, ctx: &PeerCtx, w: Wire, s: &Session) {
        let st = &self.inner.store;
        let peer = s.user;
        let nick = ctx.nick.as_str();
        let state = self.friend(&peer).map(|f| f.state);
        match w {
            Wire::Hello { .. } => {}
            Wire::FriendRequest => match state {
                None => {
                    let _ = st.upsert_friend(&peer, nick, FriendState::Incoming, ctx.code.as_deref());
                    let _ = st.set_friend_profile(&peer, nick, &ctx.avatar);
                    let _ = st.upsert_device(&s.device, Some(&peer), None, ctx.code.as_deref(), Some(s.issued_at));
                    self.emit(Event::FriendsChanged);
                    self.emit(Event::Notice(format!("{nick} quer ser seu amigo")));
                }
                Some(FriendState::Outgoing) => {
                    // os dois se adicionaram
                    let _ = st.set_friend_state(&peer, FriendState::Friend);
                    let _ = s.tx.send(Wire::FriendAccept);
                    self.became_friend(nick, s);
                }
                Some(FriendState::Friend) => {
                    let _ = s.tx.send(Wire::FriendAccept);
                }
                Some(FriendState::Incoming) => {}
            },
            Wire::FriendAccept => match state {
                Some(FriendState::Outgoing) => {
                    let _ = st.set_friend_state(&peer, FriendState::Friend);
                    self.became_friend(nick, s);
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
                s.conn.close(0, b"removido");
            }
            Wire::Profile { nick, avatar } => {
                if state.is_some() {
                    let nick: String = nick.chars().take(32).collect();
                    let _ = st.set_friend_profile(&peer, &nick, &avatar);
                    self.emit(Event::FriendsChanged);
                }
            }
            Wire::Identity { cert, revocation } => {
                if let Ok((u, d)) = cert.verify()
                    && u == peer
                    && d == s.device
                {
                    let _ = st.upsert_device(&d, Some(&u), Some(&cert.name), None, Some(cert.issued_at));
                    if let Some(sess) = self.inner.sessions.lock().unwrap().get_mut(&d) {
                        sess.issued_at = cert.issued_at;
                    }
                }
                if let Some(r) = revocation
                    && r.verify().ok() == Some(peer)
                {
                    let _ = st.set_not_before(&peer, r.not_before);
                    // derruba aparelhos dele que ficaram para trás
                    let stale: Vec<Session> = self
                        .inner
                        .sessions
                        .lock()
                        .unwrap()
                        .values()
                        .filter(|o| o.user == peer && o.issued_at < r.not_before)
                        .cloned()
                        .collect();
                    for o in stale {
                        o.conn.close(5, b"aparelho revogado");
                    }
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
                    reply: None,
                };
                if st.insert_message(&m).unwrap_or(false) {
                    let _ = st.add_unread(&peer);
                    self.emit(Event::Message { peer, id, new: true });
                    self.emit(Event::FriendsChanged);
                    if let Some(f) = file {
                        self.maybe_auto_download(id, &f);
                    }
                }
                let _ = s.tx.send(Wire::Ack { id });
            }
            Wire::DmReply { id, reply } => {
                if state == Some(FriendState::Friend) && st.set_reply(&id, &peer, &reply).unwrap_or(false) {
                    self.emit(Event::Message { peer, id, new: false });
                }
            }
            Wire::Ack { id } => {
                if let Some(m) = self.message(&id)
                    && m.peer == peer
                    && m.outgoing
                {
                    let _ = st.mark_delivered(&id, &s.device);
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
            Wire::HistoryRequest { limit } => {
                if state != Some(FriendState::Friend) {
                    return;
                }
                let msgs = st.messages(&peer, limit.min(HISTORY_LIMIT) as usize).unwrap_or_default();
                let items: Vec<HistItem> = msgs
                    .into_iter()
                    .map(|m| HistItem {
                        id: m.id,
                        ts: m.ts,
                        body: m.body,
                        file: m.file,
                        by_sender: m.outgoing,
                        deleted: m.deleted,
                    })
                    .collect();
                let n = items.len();
                if n == 0 {
                    let _ = s.tx.send(Wire::History { items: vec![], done: true });
                }
                for (i, chunk) in items.chunks(100).enumerate() {
                    let done = (i + 1) * 100 >= n;
                    let _ = s.tx.send(Wire::History { items: chunk.to_vec(), done });
                }
            }
            Wire::History { items, done } => {
                if state != Some(FriendState::Friend) {
                    return;
                }
                let mut count = 0;
                for it in items {
                    let m = Message {
                        id: it.id,
                        peer,
                        // escrita por ele = recebida por mim
                        outgoing: !it.by_sender,
                        ts: it.ts,
                        body: it.body.chars().take(8000).collect(),
                        file: it.file.clone(),
                        file_path: None,
                        status: MsgStatus::Delivered,
                        deleted: it.deleted,
                        reply: None,
                    };
                    if st.insert_message(&m).unwrap_or(false) {
                        count += 1;
                        if let Some(f) = &it.file
                            && !it.deleted
                        {
                            self.maybe_auto_download(it.id, f);
                        }
                    }
                }
                if done || count > 0 {
                    self.emit(Event::History { peer, count });
                }
            }
            w @ (Wire::GuildSync { .. }
            | Wire::GuildEvents { .. }
            | Wire::JoinRequest { .. }
            | Wire::JoinReply { .. }
            | Wire::GuildPreviewReq { .. }
            | Wire::GuildPreview { .. }
            | Wire::GuildTyping { .. }) => self.handle_guild(w, s),
            w @ (Wire::TunnelOpen { .. }
            | Wire::TunnelSend { .. }
            | Wire::TunnelClose { .. }
            | Wire::TunnelIncoming { .. }
            | Wire::TunnelRecv { .. }
            | Wire::TunnelClosed { .. }) => self.handle_relay(w, s),
            Wire::TunnelChallenge { .. } | Wire::TunnelAuth { .. } => {}
            w @ (Wire::Voice(_) | Wire::CallDecline { .. }) => self.handle_voice(w, s),
            w @ (Wire::ScreenLive { .. }
            | Wire::ScreenWatch { .. }
            | Wire::ScreenKey
            | Wire::CameraLive { .. }
            | Wire::CameraWatch { .. }
            | Wire::CameraKey) => self.handle_screen(w, s),
            w @ (Wire::Party { .. } | Wire::Party2 { .. }) => self.handle_party(w, s),
            Wire::CloneWarning => {
                self.emit(Event::Security(
                    "Um amigo viu duas cópias deste aparelho online ao mesmo tempo. Se você não abriu o Carillon em outro PC com um backup, alguém pode ter copiado sua conta: use \"Revogar outros aparelhos\" nas Configurações.".into(),
                ));
            }
        }
    }

    fn maybe_auto_download(&self, id: MsgId, f: &FileMeta) {
        if is_image(&f.name) && f.size <= AUTO_DOWNLOAD_IMAGE {
            let n = self.clone();
            let dir = self.inner.cfg.data_dir.join("media");
            tokio::spawn(async move {
                if let Err(e) = n.download(id, dir).await {
                    debug!("auto-download falhou: {e:#}");
                }
            });
        }
    }

    fn became_friend(&self, nick: &str, s: &Session) {
        self.emit(Event::FriendsChanged);
        self.emit(Event::Notice(format!("Agora você e {nick} são amigos")));
        self.on_friend_session(s);
    }

    // ---------- arquivos ----------

    /// Serve um arquivo de uma conversa com `user`: os que eu mandei e também
    /// os que ele mandou e eu guardei (assim um aparelho novo dele recupera
    /// os próprios arquivos).
    async fn serve_file(&self, user: UserId, mut send: SendStream, mut recv: RecvStream) -> Result<()> {
        let req: FileRequest = read_frame(&mut recv).await?.context("pedido vazio")?;
        let path = if let Some(m) = self.message(&req.id) {
            if m.peer != user || m.deleted || self.friend(&user).map(|f| f.state) != Some(FriendState::Friend) {
                bail!("sem permissão");
            }
            m.file_path.context("sem caminho")?
        } else {
            let m = self.guild_message(&req.id).context("arquivo desconhecido")?;
            let ok = !m.deleted
                && self.inner.store.guild_joined(&m.guild).unwrap_or(false)
                && self.guild(&m.guild).is_some_and(|s| s.is_member(&user));
            if !ok {
                bail!("sem permissão");
            }
            m.file_path.filter(|p| Path::new(p).exists()).context("não tenho esse arquivo")?
        };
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
        } else if let Some(m) = self.guild_message(&id) {
            self.emit(Event::GuildMessage { guild: m.guild, channel: m.channel, id, new: false });
        }
        res
    }

    async fn download_inner(&self, id: MsgId, dir: PathBuf) -> Result<()> {
        let (meta, sessions, guild) = if let Some(m) = self.message(&id) {
            let mut v = self.sessions_of(&m.peer);
            v.sort_by_key(|s| std::cmp::Reverse(s.since));
            (m.file.clone(), v, false)
        } else {
            let m = self.guild_message(&id).context("mensagem não existe")?;
            (m.file.clone(), self.guild_file_sessions(&m), true)
        };
        let meta = meta.context("sem arquivo")?;
        if sessions.is_empty() {
            bail!(if guild { "ninguém que tem o arquivo está online" } else { "o amigo está offline" });
        }
        let mut last = anyhow!("ninguém tinha o arquivo");
        for s in sessions {
            match self.fetch_from(&s, id, &meta, &dir).await {
                Ok(dest) => {
                    if guild {
                        self.inner.store.gmsg_set_file_path(&id, &dest.to_string_lossy())?;
                    } else {
                        self.inner.store.set_file_path(&id, &dest.to_string_lossy())?;
                    }
                    if !dir.ends_with("media") {
                        self.emit(Event::FileSaved { id, path: dest });
                    }
                    return Ok(());
                }
                Err(e) => last = e,
            }
        }
        Err(last)
    }

    async fn fetch_from(&self, s: &Session, id: MsgId, meta: &FileMeta, dir: &Path) -> Result<PathBuf> {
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
        Ok(dest)
    }
}

struct PeerCtx {
    nick: String,
    avatar: Vec<u8>,
    code: Option<String>,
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

/// Nome, tamanho e hash BLAKE3 (em thread separada: arquivos grandes demoram).
pub(crate) async fn file_meta(path: PathBuf) -> Result<FileMeta> {
    tokio::task::spawn_blocking(move || -> Result<FileMeta> {
        let size = std::fs::metadata(&path)?.len();
        let mut h = blake3::Hasher::new();
        h.update_mmap_rayon_free(&path)?;
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "arquivo".into());
        Ok(FileMeta { name, size, hash: *h.finalize().as_bytes() })
    })
    .await?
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
/// Tamanho máximo de uma foto de perfil/ícone (o que os outros aceitam).
pub const MAX_AVATAR: usize = 256 * 1024;

/// GIF animado → quadrado 128 (ou menor) que caiba em `MAX_AVATAR`, ainda animado.
/// `None` = tem um quadro só.
fn animated_avatar(path: &Path) -> Result<Option<Vec<u8>>> {
    use image::{AnimationDecoder, Frame, codecs::gif::{GifDecoder, GifEncoder, Repeat}};
    let dec = GifDecoder::new(std::io::BufReader::new(std::fs::File::open(path)?))?;
    let frames: Vec<Frame> = dec.into_frames().take(300).collect::<std::result::Result<_, _>>()?;
    if frames.len() < 2 {
        return Ok(None);
    }
    // tenta tamanhos e "pulos" de quadros até caber
    for (side, step) in [(128u32, 1usize), (112, 1), (96, 1), (96, 2), (80, 2), (64, 2), (64, 3), (48, 4)] {
        let mut out = Vec::new();
        {
            let mut enc = GifEncoder::new_with_speed(&mut out, 10);
            enc.set_repeat(Repeat::Infinite)?;
            let mut i = 0;
            while i < frames.len() {
                let f = &frames[i];
                // junta o tempo dos quadros pulados
                let ms: u32 = frames[i..(i + step).min(frames.len())]
                    .iter()
                    .map(|f| {
                        let (n, d) = f.delay().numer_denom_ms();
                        if d == 0 { 100 } else { n / d }
                    })
                    .sum();
                let img = f.buffer();
                let (w, h) = img.dimensions();
                let s = w.min(h);
                let sq = image::imageops::crop_imm(img, (w - s) / 2, (h - s) / 2, s, s).to_image();
                let small = image::imageops::resize(&sq, side, side, image::imageops::FilterType::Triangle);
                enc.encode_frame(Frame::from_parts(small, 0, 0, image::Delay::from_numer_denom_ms(ms.max(20), 1)))?;
                i += step;
            }
        }
        if out.len() <= MAX_AVATAR {
            return Ok(Some(out));
        }
    }
    anyhow::bail!("esse GIF é pesado demais para foto (mesmo pequeno passa de 256 KB); tente um mais curto")
}

pub fn make_avatar(path: &Path) -> Result<Vec<u8>> {
    // GIF animado: continua animado (versões antigas mostram o primeiro quadro)
    if std::fs::read(path).is_ok_and(|b| b.starts_with(b"GIF8"))
        && let Some(g) = animated_avatar(path)?
    {
        return Ok(g);
    }
    let img = image::open(path).with_context(|| format!("abrindo {}", path.display()))?;
    let (w, h) = (img.width(), img.height());
    let side = w.min(h);
    let img = img.crop_imm((w - side) / 2, (h - side) / 2, side, side);
    let img = img.resize_exact(128, 128, image::imageops::FilterType::Lanczos3);
    let mut out = std::io::Cursor::new(Vec::new());
    img.write_to(&mut out, image::ImageFormat::Png)?;
    Ok(out.into_inner())
}
