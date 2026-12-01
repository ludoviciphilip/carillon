//! Ligação com um aparelho: conexão QUIC direta ou **túnel** por um relay de guilda.
//!
//! No modo relay, membros não conectam entre si: cada um conecta só ao relay, e o relay
//! repassa tudo (controle, datagramas de voz, streams de tela e arquivos). Para o resto do
//! nó um túnel parece uma sessão comum: mesmo `Session`, mesmos laços de leitura.
//!
//! Prefixos no relay (membro → relay maiúsculo, relay → membro minúsculo):
//! - stream bi/uni `T` + aparelho destino (32) … → `t` + aparelho origem (32) …
//! - stream uni `U` + n + n×destino + conteúdo (o relay copia para cada um)
//! - datagrama `T` + destino + conteúdo → `t` + origem + conteúdo
//! - datagrama `M` + n + n×destino + conteúdo (vários destinos de uma vez)

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use anyhow::{Result, anyhow};
use bytes::Bytes;
use iroh::EndpointId;
use iroh::endpoint::{Connection, RecvStream, SendStream};
use tokio::io::AsyncWriteExt;
use tokio::sync::{Mutex as AMutex, Notify, mpsc};

pub(crate) const TO: u8 = b'T';
pub(crate) const FROM: u8 = b't';
pub(crate) const MULTI_STREAM: u8 = b'U';
pub(crate) const MULTI_DGRAM: u8 = b'M';

static NEXT_ID: AtomicUsize = AtomicUsize::new(1 << 40);

/// Túnel até `peer` passando por `relay`.
pub(crate) struct Tunnel {
    pub relay: Connection,
    pub relay_device: EndpointId,
    relay_tx: mpsc::UnboundedSender<crate::proto::Wire>,
    pub peer: EndpointId,
    id: usize,
    closed: AtomicBool,
    notify: Notify,
    pub(crate) dgram_tx: mpsc::UnboundedSender<Bytes>,
    dgram_rx: AMutex<mpsc::UnboundedReceiver<Bytes>>,
    pub(crate) uni_tx: mpsc::UnboundedSender<RecvStream>,
    uni_rx: AMutex<mpsc::UnboundedReceiver<RecvStream>>,
    pub(crate) bi_tx: mpsc::UnboundedSender<(SendStream, RecvStream)>,
    bi_rx: AMutex<mpsc::UnboundedReceiver<(SendStream, RecvStream)>>,
    /// Bytes do canal de controle vindos do relay (vão para o lado de leitura da sessão).
    pub(crate) ctrl_in: mpsc::UnboundedSender<Vec<u8>>,
}

impl Tunnel {
    /// Cria o túnel e devolve as pontas do canal de controle (para `run_session`) e a
    /// fila de saída do controle (bytes que devem ir ao relay como `TunnelSend`).
    pub(crate) fn new(
        relay: Connection,
        relay_device: EndpointId,
        relay_tx: mpsc::UnboundedSender<crate::proto::Wire>,
        peer: EndpointId,
    ) -> (Arc<Tunnel>, tokio::io::DuplexStream, mpsc::UnboundedReceiver<Vec<u8>>) {
        let (dgram_tx, dgram_rx) = mpsc::unbounded_channel();
        let (uni_tx, uni_rx) = mpsc::unbounded_channel();
        let (bi_tx, bi_rx) = mpsc::unbounded_channel();
        let (ctrl_in, ctrl_in_rx) = mpsc::unbounded_channel();
        let t = Arc::new(Tunnel {
            relay,
            relay_device,
            relay_tx,
            peer,
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            closed: AtomicBool::new(false),
            notify: Notify::new(),
            dgram_tx,
            dgram_rx: AMutex::new(dgram_rx),
            uni_tx,
            uni_rx: AMutex::new(uni_rx),
            bi_tx,
            bi_rx: AMutex::new(bi_rx),
            ctrl_in,
        });
        // canal de controle: a sessão lê/escreve `ours`; a bomba liga `theirs` ao relay
        let (ours, theirs) = tokio::io::duplex(256 * 1024);
        let (mut rd, mut wr) = tokio::io::split(theirs);
        let (out_tx, out_rx) = mpsc::unbounded_channel::<Vec<u8>>();
        // sessão → relay
        {
            let t = t.clone();
            tokio::spawn(async move {
                use tokio::io::AsyncReadExt;
                let mut buf = vec![0u8; 32 * 1024];
                loop {
                    tokio::select! {
                        r = rd.read(&mut buf) => match r {
                            Ok(0) | Err(_) => break,
                            Ok(n) => {
                                if out_tx.send(buf[..n].to_vec()).is_err() {
                                    break;
                                }
                            }
                        },
                        _ = t.notify.notified() => break,
                    }
                }
            });
        }
        // relay → sessão
        {
            let t = t.clone();
            let mut ctrl_in_rx = ctrl_in_rx;
            tokio::spawn(async move {
                loop {
                    tokio::select! {
                        m = ctrl_in_rx.recv() => match m {
                            Some(b) => {
                                if wr.write_all(&b).await.is_err() {
                                    break;
                                }
                            }
                            None => break,
                        },
                        _ = t.notify.notified() => break,
                    }
                }
                let _ = wr.shutdown().await;
            });
        }
        (t, ours, out_rx)
    }

    pub(crate) fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Relaxed) || self.relay.close_reason().is_some()
    }

    /// Fecha por aqui: avisa o relay (que avisa o outro lado).
    pub(crate) fn close(&self) {
        if !self.closed.load(Ordering::Relaxed) {
            let _ = self.relay_tx.send(crate::proto::Wire::TunnelClose { to: *self.peer.as_bytes() });
        }
        self.mark_closed();
    }

    /// Fechado (pelo outro lado ou pelo relay).
    pub(crate) fn mark_closed(&self) {
        if !self.closed.swap(true, Ordering::Relaxed) {
            self.notify.notify_waiters();
            // acorda também quem chegar depois
            self.notify.notify_one();
        }
    }

    async fn wait_closed(&self) {
        if self.is_closed() {
            return;
        }
        self.notify.notified().await;
    }
}

/// Conexão direta ou túnel.
#[derive(Clone)]
pub(crate) enum Link {
    Direct(Connection),
    Tunnel(Arc<Tunnel>),
}

impl Link {
    pub fn remote_id(&self) -> EndpointId {
        match self {
            Link::Direct(c) => c.remote_id(),
            Link::Tunnel(t) => t.peer,
        }
    }

    pub fn is_tunnel(&self) -> bool {
        matches!(self, Link::Tunnel(_))
    }

    pub fn alive(&self) -> bool {
        match self {
            Link::Direct(c) => c.close_reason().is_none(),
            Link::Tunnel(t) => !t.is_closed(),
        }
    }

    pub fn stable_id(&self) -> usize {
        match self {
            Link::Direct(c) => c.stable_id(),
            Link::Tunnel(t) => t.id,
        }
    }

    /// Fecha. No túnel, avisa o relay (que avisa o outro lado).
    pub fn close(&self, code: u32, reason: &[u8]) {
        match self {
            Link::Direct(c) => c.close(code.into(), reason),
            Link::Tunnel(t) => t.close(),
        }
    }

    /// Latência até o aparelho (no túnel: ida ao relay ×2, aproximado).
    pub fn rtt(&self) -> Option<Duration> {
        let c = match self {
            Link::Direct(c) => c,
            Link::Tunnel(t) => &t.relay,
        };
        let r = c.paths().iter().find(|p| p.is_selected()).map(|p| p.rtt())?;
        Some(if self.is_tunnel() { r * 2 } else { r })
    }

    /// Caminho direto por IP? (túnel nunca é)
    pub fn is_ip(&self) -> bool {
        match self {
            Link::Direct(c) => c.paths().iter().any(|p| p.is_selected() && p.is_ip()),
            Link::Tunnel(_) => false,
        }
    }

    /// IPs do outro lado que conheço (túnel: nenhum).
    pub fn remote_ips(&self) -> Vec<String> {
        match self {
            Link::Direct(c) => c.paths().iter().filter(|p| p.is_ip()).map(|p| format!("{:?}", p.remote_addr())).collect(),
            Link::Tunnel(_) => vec![],
        }
    }

    pub fn send_datagram(&self, d: Bytes) -> Result<()> {
        match self {
            Link::Direct(c) => c.send_datagram(d).map_err(|e| anyhow!("{e}")),
            Link::Tunnel(t) => {
                let mut v = Vec::with_capacity(d.len() + 33);
                v.push(TO);
                v.extend_from_slice(t.peer.as_bytes());
                v.extend_from_slice(&d);
                t.relay.send_datagram(Bytes::from(v)).map_err(|e| anyhow!("{e}"))
            }
        }
    }

    pub async fn read_datagram(&self) -> Result<Bytes> {
        match self {
            Link::Direct(c) => Ok(c.read_datagram().await?),
            Link::Tunnel(t) => {
                let mut rx = t.dgram_rx.lock().await;
                tokio::select! {
                    d = rx.recv() => d.ok_or_else(|| anyhow!("túnel fechado")),
                    _ = t.wait_closed() => Err(anyhow!("túnel fechado")),
                }
            }
        }
    }

    pub async fn open_uni(&self) -> Result<SendStream> {
        match self {
            Link::Direct(c) => Ok(c.open_uni().await?),
            Link::Tunnel(t) => {
                let mut s = t.relay.open_uni().await?;
                s.write_u8(TO).await?;
                s.write_all(t.peer.as_bytes()).await?;
                Ok(s)
            }
        }
    }

    pub async fn open_bi(&self) -> Result<(SendStream, RecvStream)> {
        match self {
            Link::Direct(c) => Ok(c.open_bi().await?),
            Link::Tunnel(t) => {
                let (mut s, r) = t.relay.open_bi().await?;
                s.write_u8(TO).await?;
                s.write_all(t.peer.as_bytes()).await?;
                Ok((s, r))
            }
        }
    }

    pub async fn accept_uni(&self) -> Result<RecvStream> {
        match self {
            Link::Direct(c) => Ok(c.accept_uni().await?),
            Link::Tunnel(t) => {
                let mut rx = t.uni_rx.lock().await;
                tokio::select! {
                    d = rx.recv() => d.ok_or_else(|| anyhow!("túnel fechado")),
                    _ = t.wait_closed() => Err(anyhow!("túnel fechado")),
                }
            }
        }
    }

    pub async fn accept_bi(&self) -> Result<(SendStream, RecvStream)> {
        match self {
            Link::Direct(c) => Ok(c.accept_bi().await?),
            Link::Tunnel(t) => {
                let mut rx = t.bi_rx.lock().await;
                tokio::select! {
                    d = rx.recv() => d.ok_or_else(|| anyhow!("túnel fechado")),
                    _ = t.wait_closed() => Err(anyhow!("túnel fechado")),
                }
            }
        }
    }
}

/// Junta vários destinos num datagrama só para o relay (`M` + n + destinos + conteúdo).
pub(crate) fn multi_dgram(targets: &[EndpointId], inner: &[u8]) -> Bytes {
    let mut v = Vec::with_capacity(2 + targets.len() * 32 + inner.len());
    v.push(MULTI_DGRAM);
    v.push(targets.len() as u8);
    for t in targets {
        v.extend_from_slice(t.as_bytes());
    }
    v.extend_from_slice(inner);
    Bytes::from(v)
}

/// O que cada lado assina para provar, pelo túnel, que é o aparelho que diz ser.
pub(crate) fn auth_msg(challenge: &[u8; 32], signer: &EndpointId, other: &EndpointId) -> Vec<u8> {
    let mut m = b"carillon-tunnel-v1".to_vec();
    m.extend_from_slice(challenge);
    m.extend_from_slice(signer.as_bytes());
    m.extend_from_slice(other.as_bytes());
    m
}
