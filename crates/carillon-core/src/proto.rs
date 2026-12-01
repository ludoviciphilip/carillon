//! Protocolo entre dois nós Carillon.
//!
//! Uma conexão QUIC por par de amigos. O primeiro stream bidirecional é o de
//! controle (quadros `Wire`); streams seguintes começam com um byte de tipo.
//! Quadros: u32 big-endian com o tamanho + postcard.

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};

use crate::{
    guild::{ChannelId, GuildId, InviteId, Signed},
    identity::{DeviceCert, Revocation},
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

pub const ALPN: &[u8] = b"carillon/2";
/// 3 = guildas. O ALPN continua `carillon/2`: quadros desconhecidos são
/// ignorados, então versões vizinhas conversam.
pub const PROTO_VERSION: u32 = 3;

pub const STREAM_CONTROL: u8 = 1;
pub const STREAM_FILE: u8 = 2;

pub const MAX_FRAME: usize = 2 << 20;

pub type MsgId = [u8; 16];

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FileMeta {
    pub name: String,
    pub size: u64,
    pub hash: [u8; 32],
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Wire {
    /// Primeiro quadro de cada lado.
    /// `code`: código de amizade atual de quem manda (endereços para rediscar).
    /// `cert`: prova de que este aparelho pertence à conta. `nonce`: muda a
    /// cada vez que o app abre (detecta duas cópias do mesmo aparelho).
    Hello {
        version: u32,
        nick: String,
        avatar: Vec<u8>,
        code: String,
        cert: DeviceCert,
        revocation: Option<Revocation>,
        nonce: u64,
    },
    /// Certificado novo e/ou revogação (depois de "revogar outros aparelhos").
    Identity { cert: DeviceCert, revocation: Option<Revocation> },
    /// Aparelho novo pedindo o histórico da conversa (até `limit` mensagens).
    HistoryRequest { limit: u32 },
    /// Pedaço do histórico, do ponto de vista de quem manda.
    History { items: Vec<HistItem>, done: bool },
    /// "Vi duas cópias do seu aparelho ao mesmo tempo."
    CloneWarning,
    /// "Quero ser seu amigo" (enviado logo após o Hello por quem adicionou).
    FriendRequest,
    /// Pedido aceito.
    FriendAccept,
    /// Amizade desfeita / pedido recusado.
    FriendRemove,
    /// Perfil mudou.
    Profile { nick: String, avatar: Vec<u8> },
    /// Mensagem direta.
    Dm { id: MsgId, ts: i64, body: String, file: Option<FileMeta> },
    /// Recebi a mensagem (ou o pedido de apagar) `id`.
    Ack { id: MsgId },
    /// Apaga a mensagem `id` (só o autor pode).
    Delete { id: MsgId },
    /// Está digitando.
    Typing,
    // ----- guildas (só acrescentar daqui para baixo) -----
    /// "Destes aparelhos, tenho até tal evento": o outro manda o que falta.
    GuildSync { guild: GuildId, have: Vec<([u8; 32], u64)> },
    GuildEvents { guild: GuildId, events: Vec<Signed> },
    /// Quem tem um convite pede para entrar (recebe a guilda inteira).
    JoinRequest { guild: GuildId, invite: InviteId },
    JoinReply { guild: GuildId, ok: bool, reason: String },
    GuildTyping { guild: GuildId, channel: ChannelId },
    // ----- voz -----
    /// Meu estado de voz (sala, mudo, surdo, tocando).
    Voice(crate::node::VoiceState),
    CallDecline { room: crate::node::Room },
    // ----- tela -----
    /// Comecei (Some) ou parei (None) de transmitir a tela nesta sala.
    ScreenLive { room: crate::node::Room, info: Option<crate::node::ScreenInfo> },
    /// Quero (ou não quero mais) assistir a sua tela.
    ScreenWatch { room: crate::node::Room, on: bool },
    /// Perdi quadros: mande um quadro-chave.
    ScreenKey,
    // ----- câmera -----
    CameraLive { room: crate::node::Room, info: Option<crate::node::ScreenInfo> },
    CameraWatch { room: crate::node::Room, on: bool },
    CameraKey,
    // ----- assistir junto -----
    Party { room: crate::node::Room, rev: u64, by: [u8; 32], video: Option<crate::node::PartyVideo> },
    /// Atividade completa (vídeo ou música, com fila).
    Party2 { room: crate::node::Room, rev: u64, by: [u8; 32], state: Option<crate::node::PartyState> },
    /// A DM `id` (mandada logo antes, no mesmo stream) responde a `reply`. Separado do
    /// `Dm` para versões antigas continuarem recebendo a mensagem (só sem o vínculo).
    DmReply { id: MsgId, reply: MsgId },
    /// Prévia de uma guilda a partir de um convite (para o cartão no chat).
    GuildPreviewReq { guild: GuildId, invite: InviteId },
    GuildPreview { guild: GuildId, info: Option<GuildPreview> },
    // ---- túneis por um relay de guilda (v0.15). Membro → relay:
    /// Abrir um túnel com `to` (aparelho) por mim, em nome da guilda `guild`.
    TunnelOpen { guild: GuildId, to: [u8; 32] },
    /// Bytes do canal de controle para `to`.
    TunnelSend { to: [u8; 32], data: Vec<u8> },
    TunnelClose { to: [u8; 32] },
    // Relay → membro:
    /// `from` abriu um túnel com você por mim.
    TunnelIncoming { guild: GuildId, from: [u8; 32] },
    TunnelRecv { from: [u8; 32], data: Vec<u8> },
    TunnelClosed { from: [u8; 32] },
    // Dentro do túnel (prova de que o outro lado é mesmo o aparelho, não o relay):
    TunnelChallenge { c: [u8; 32] },
    TunnelAuth { sig: Vec<u8> },
}

/// O que um membro conta sobre a guilda para quem recebeu um convite.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuildPreview {
    pub name: String,
    pub icon: Vec<u8>,
    /// Tópico do primeiro canal de texto (a "descrição" da guilda).
    pub about: String,
    pub members: u32,
    pub online: u32,
    /// Convite ainda vale?
    pub valid: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HistItem {
    pub id: MsgId,
    pub ts: i64,
    pub body: String,
    pub file: Option<FileMeta>,
    /// Escrita por quem está mandando o histórico.
    pub by_sender: bool,
    pub deleted: bool,
}

/// Pedido de arquivo num stream próprio.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileRequest {
    pub id: MsgId,
    pub offset: u64,
}

pub async fn write_frame<T: Serialize, W: tokio::io::AsyncWrite + Unpin>(s: &mut W, v: &T) -> Result<()> {
    let buf = postcard::to_stdvec(v)?;
    if buf.len() > MAX_FRAME {
        bail!("quadro grande demais ({} bytes)", buf.len());
    }
    s.write_u32(buf.len() as u32).await?;
    s.write_all(&buf).await?;
    Ok(())
}

/// Lê um quadro cru (`Ok(None)` no fim do stream).
pub async fn read_raw<R: tokio::io::AsyncRead + Unpin>(r: &mut R) -> Result<Option<Vec<u8>>> {
    let len = match r.read_u32().await {
        Ok(l) => l as usize,
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    if len > MAX_FRAME {
        bail!("quadro grande demais ({len} bytes)");
    }
    let mut buf = vec![0u8; len];
    r.read_exact(&mut buf).await?;
    Ok(Some(buf))
}

/// `Ok(None)` quando o stream terminou de forma limpa.
pub async fn read_frame<T: for<'de> Deserialize<'de>, R: tokio::io::AsyncRead + Unpin>(r: &mut R) -> Result<Option<T>> {
    let len = match r.read_u32().await {
        Ok(l) => l as usize,
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    if len > MAX_FRAME {
        bail!("quadro grande demais ({len} bytes)");
    }
    let mut buf = vec![0u8; len];
    r.read_exact(&mut buf).await?;
    Ok(Some(postcard::from_bytes(&buf)?))
}

pub fn new_msg_id() -> MsgId {
    rand::random()
}
