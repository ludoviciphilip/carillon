//! carillon-probe: fase 0 do Carillon.
//!
//! Testa, entre dois PCs reais, o que o app final vai precisar da rede:
//! conexão por código (sem IP), caminho direto vs relay, latência, rajada de
//! pacotes no ritmo de uma chamada de voz (perda e jitter), vazão para arquivos
//! e um chat de texto simples. Gera um relatório que aparece dos dois lados.

mod code;

use std::{
    collections::HashMap,
    io::Write as _,
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, bail};
use bytes::Bytes;
use clap::{Parser, Subcommand};
use code::Invite;
use iroh::{
    Endpoint, EndpointId, RelayMode, TransportAddr, Watcher,
    endpoint::{Connection, PathEvent, RecvStream, SendStream, presets},
};
use n0_future::StreamExt;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    sync::mpsc,
};

const ALPN: &[u8] = b"carillon/probe/1";
const VERSION: &str = env!("CARGO_PKG_VERSION");

const K_HELLO: u8 = 1;
const K_PING: u8 = 2;
const K_DOWN: u8 = 3;
const K_UP: u8 = 4;
const K_REPORT: u8 = 5;

const VOICE_PACKETS: u32 = 250; // 5 s de "voz": 1 pacote a cada 20 ms
const VOICE_SIZE: usize = 160; // ~ um quadro Opus de 64 kbit/s
const BULK_SECS: u32 = 6;

#[derive(Parser)]
#[command(name = "carillon-probe", version, about = "Teste de conexão P2P do Carillon (fase 0)")]
struct Cli {
    /// Seu apelido
    #[arg(long, global = true)]
    nick: Option<String>,
    /// Não usar nenhum relay: só conexão direta (máxima privacidade)
    #[arg(long, global = true)]
    no_relay: bool,
    /// (teste) Forçar tudo pelo relay, sem conexão direta
    #[arg(long, global = true, hide = true)]
    relay_only: bool,
    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// Cria uma sala e mostra o código para os amigos
    Host,
    /// Entra na sala de alguém com o código
    Join { code: String },
}

#[tokio::main]
async fn main() {
    if std::env::var_os("RUST_LOG").is_some() {
        tracing_subscriber::fmt()
            .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
            .with_writer(std::io::stderr)
            .init();
    }
    let interactive = std::env::args().len() <= 1;
    let res = run(interactive).await;
    if let Err(e) = &res {
        eprintln!("\n✖ Erro: {e:#}");
    }
    if interactive {
        println!("\nPressione Enter para fechar.");
        let _ = std::io::stdin().read_line(&mut String::new());
    }
    if res.is_err() {
        std::process::exit(1);
    }
}

async fn run(interactive: bool) -> Result<()> {
    let cli = Cli::parse();
    println!("🔔 Carillon probe v{VERSION} — teste de conexão P2P\n");
    let (cmd, nick, no_relay) = match cli.cmd {
        Some(c) => (c, cli.nick.unwrap_or_else(default_nick), cli.no_relay),
        None if interactive => ask_interactive()?,
        None => bail!("use `host` ou `join <código>`"),
    };
    let ep = bind(no_relay, cli.relay_only).await?;
    match cmd {
        Cmd::Host => host(ep, nick, no_relay).await,
        Cmd::Join { code } => join(ep, nick, &code).await,
    }
}

fn default_nick() -> String {
    std::env::var("USERNAME")
        .or_else(|_| std::env::var("USER"))
        .unwrap_or_else(|_| "anônimo".into())
}

fn prompt(q: &str) -> Result<String> {
    print!("{q}");
    std::io::stdout().flush()?;
    let mut s = String::new();
    std::io::stdin().read_line(&mut s)?;
    Ok(s.trim().to_string())
}

fn ask_interactive() -> Result<(Cmd, String, bool)> {
    let nick = prompt(&format!("Seu apelido [{}]: ", default_nick()))?;
    let nick = if nick.is_empty() { default_nick() } else { nick };
    println!("\n  1) Entrar na sala de alguém (colar código)");
    println!("  2) Criar uma sala (eu hospedo)");
    let op = prompt("\nEscolha [1]: ")?;
    if op == "2" {
        let r = prompt("Usar relay quando a conexão direta falhar? [S/n]: ")?;
        let no_relay = r.eq_ignore_ascii_case("n");
        return Ok((Cmd::Host, nick, no_relay));
    }
    let code = prompt("\nCole o código (botão direito cola no terminal): ")?;
    Ok((Cmd::Join { code }, nick, false))
}

async fn bind(no_relay: bool, relay_only: bool) -> Result<Endpoint> {
    let ep = if no_relay {
        // Sem relay e sem descoberta via DNS da n0: nada sai da máquina além
        // dos pacotes para o próprio amigo.
        Endpoint::builder(presets::Minimal)
            .relay_mode(RelayMode::Disabled)
            .alpns(vec![ALPN.to_vec()])
            .bind()
            .await?
    } else {
        let mut b = Endpoint::builder(presets::N0).alpns(vec![ALPN.to_vec()]);
        if relay_only {
            b = b.clear_ip_transports();
        }
        b.bind().await?
    };
    if !no_relay {
        print!("Conectando à rede… ");
        std::io::stdout().flush()?;
        if tokio::time::timeout(Duration::from_secs(10), ep.online()).await.is_err() {
            println!("relay não respondeu em 10 s (seguindo só com conexão direta)");
        } else {
            println!("ok");
        }
    }
    // Dá um tempo para o relatório de rede (IP público, tipo de NAT) sair.
    let mut nr = ep.net_report();
    let _ = tokio::time::timeout(Duration::from_secs(3), async {
        while nr.get().is_none() {
            if nr.updated().await.is_err() {
                break;
            }
        }
    })
    .await;
    Ok(ep)
}

fn net_summary(ep: &Endpoint) -> String {
    let mut out = String::new();
    if let Some(r) = ep.net_report().get() {
        out += &format!(
            "  UDP IPv4: {}   UDP IPv6: {}\n",
            yes(r.udp_v4),
            yes(r.udp_v6)
        );
        if let Some(v4) = r.global_v4 {
            out += &format!("  IPv4 público visto de fora: {}\n", mask_ip(&v4.to_string()));
        }
        if let Some(v6) = r.global_v6 {
            out += &format!("  IPv6 público visto de fora: {}\n", mask_ip(&v6.to_string()));
        }
        match r.mapping_varies_by_dest_ipv4 {
            Some(true) => out += "  NAT IPv4: simétrico (hole punching difícil)\n",
            Some(false) => out += "  NAT IPv4: amigável (hole punching deve funcionar)\n",
            None => {}
        }
        if let Some(u) = &r.preferred_relay {
            out += &format!("  Relay mais próximo: {u}\n");
        }
    } else {
        out += "  (sem relatório de rede: modo sem relay não descobre IP público)\n";
    }
    let addr = ep.addr();
    let ips: Vec<String> = addr.ip_addrs().map(|a| mask_ip(&a.to_string())).collect();
    out += &format!("  Endereços diretos anunciados: {}\n", ips.len());
    for ip in ips {
        out += &format!("    {ip}\n");
    }
    out
}

fn yes(b: bool) -> &'static str {
    if b { "sim" } else { "não" }
}

/// Esconde o meio do IP no relatório (que pode ser colado em público).
fn mask_ip(s: &str) -> String {
    if s.starts_with('[') || s.matches(':').count() > 1 {
        let (host, port) = s.rsplit_once(':').unwrap_or((s, ""));
        let host = host.trim_matches(|c| c == '[' || c == ']');
        let parts: Vec<&str> = host.split(':').collect();
        if host.starts_with("fe80") || host.starts_with("fd") || host.starts_with("fc") || host == "::1" {
            return format!("[{host}]:{port} (local)");
        }
        return format!(
            "[{}:{}:…]:{port}",
            parts.first().unwrap_or(&""),
            parts.get(1).unwrap_or(&"")
        );
    }
    let (host, port) = s.rsplit_once(':').unwrap_or((s, ""));
    let o: Vec<&str> = host.split('.').collect();
    let second = o.get(1).and_then(|x| x.parse::<u8>().ok()).unwrap_or(0);
    let private = host.starts_with("10.")
        || host.starts_with("192.168.")
        || host.starts_with("127.")
        || (host.starts_with("172.") && (16..32).contains(&second))
        || (host.starts_with("100.") && (64..128).contains(&second));
    if private || o.len() != 4 {
        return format!("{s} (local)");
    }
    format!("{}.{}.x.x:{port}", o[0], o[1])
}

fn describe(addr: &TransportAddr) -> String {
    match addr {
        TransportAddr::Ip(a) if a.is_ipv4() => format!("DIRETO IPv4 ({})", mask_ip(&a.to_string())),
        TransportAddr::Ip(a) => format!("DIRETO IPv6 ({})", mask_ip(&a.to_string())),
        TransportAddr::Relay(u) => format!("RELAY ({u})"),
        other => format!("{other:?}"),
    }
}

fn selected_path(conn: &Connection) -> Option<(String, Duration, bool)> {
    let paths = conn.paths();
    let p = paths.iter().find(|p| p.is_selected())?;
    Some((describe(p.remote_addr()), p.rtt(), p.is_ip()))
}

/// Imprime mudanças de caminho (relay → direto etc.) e guarda quando o
/// primeiro caminho direto foi escolhido.
fn watch_paths(conn: Connection, who: String, t0: Instant, first_direct: Arc<Mutex<Option<Duration>>>) {
    tokio::spawn(async move {
        let mut ev = conn.path_events();
        if let Some((d, rtt, ip)) = selected_path(&conn) {
            println!("  ↳ [{who}] caminho: {d}, RTT {} ms", rtt.as_millis());
            if ip {
                first_direct.lock().unwrap().get_or_insert(t0.elapsed());
            }
        }
        while let Some(e) = ev.next().await {
            if let PathEvent::Selected { .. } = e
                && let Some((d, rtt, ip)) = selected_path(&conn)
            {
                println!(
                    "  ↳ [{who}] caminho mudou ({:.1} s): {d}, RTT {} ms",
                    t0.elapsed().as_secs_f32(),
                    rtt.as_millis()
                );
                if ip {
                    first_direct.lock().unwrap().get_or_insert(t0.elapsed());
                }
            }
        }
    });
}

// ---------- framing ----------

async fn write_frame(s: &mut SendStream, data: &[u8]) -> Result<()> {
    s.write_u32(data.len() as u32).await?;
    s.write_all(data).await?;
    Ok(())
}

async fn read_frame(r: &mut RecvStream) -> Result<Option<Vec<u8>>> {
    let len = match r.read_u32().await {
        Ok(l) => l as usize,
        Err(_) => return Ok(None),
    };
    if len > 1 << 20 {
        bail!("quadro grande demais");
    }
    let mut buf = vec![0u8; len];
    r.read_exact(&mut buf).await?;
    Ok(Some(buf))
}

// ---------- host ----------

type Peers = Arc<Mutex<HashMap<EndpointId, (String, mpsc::UnboundedSender<String>)>>>;

async fn host(ep: Endpoint, nick: String, no_relay: bool) -> Result<()> {
    let invite = Invite { addr: ep.addr(), nick: nick.clone() };
    println!("\nSua rede:\n{}", net_summary(&ep));
    if no_relay && invite.addr.ip_addrs().all(|a| a.is_ipv4()) {
        println!("⚠ Modo sem relay e sem IPv6: amigos fora da sua rede local só entram se a porta estiver aberta no roteador.\n");
    }
    println!("════════ CÓDIGO DA SALA (mande para o amigo) ════════\n");
    println!("{}\n", invite.encode());
    println!("═════════════════════════════════════════════════════");
    println!("Aguardando amigos… (o que você digitar aqui vai para o chat; Ctrl+C sai)\n");

    let peers: Peers = Default::default();
    // stdin do host → todo mundo
    {
        let peers = peers.clone();
        let nick = nick.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(tokio::io::stdin()).lines();
            while let Ok(Some(l)) = lines.next_line().await {
                if l.trim().is_empty() {
                    continue;
                }
                broadcast(&peers, None, &format!("{nick}: {l}"));
            }
        });
    }

    while let Some(incoming) = ep.accept().await {
        let peers = peers.clone();
        let my_nick = nick.clone();
        tokio::spawn(async move {
            let conn = match incoming.await {
                Ok(c) => c,
                Err(e) => {
                    println!("  conexão recusada/falhou: {e}");
                    return;
                }
            };
            let id = conn.remote_id();
            if let Err(e) = serve_peer(conn, peers.clone(), my_nick).await {
                println!("  [{}] erro: {e:#}", id.fmt_short());
            }
            let gone = peers.lock().unwrap().remove(&id);
            if let Some((n, _)) = gone {
                println!("— {n} saiu —");
                broadcast(&peers, None, &format!("— {n} saiu —"));
            }
        });
    }
    Ok(())
}

fn broadcast(peers: &Peers, except: Option<EndpointId>, msg: &str) {
    for (id, (_, tx)) in peers.lock().unwrap().iter() {
        if Some(*id) != except {
            let _ = tx.send(msg.to_string());
        }
    }
}

async fn serve_peer(conn: Connection, peers: Peers, my_nick: String) -> Result<()> {
    let id = conn.remote_id();
    let t0 = Instant::now();
    // datagramas: eco puro (teste de voz)
    {
        let conn = conn.clone();
        tokio::spawn(async move {
            while let Ok(d) = conn.read_datagram().await {
                let _ = conn.send_datagram(d);
            }
        });
    }
    let mut who = id.fmt_short().to_string();
    loop {
        let (mut send, mut recv) = match conn.accept_bi().await {
            Ok(s) => s,
            Err(_) => return Ok(()),
        };
        let kind = recv.read_u8().await?;
        match kind {
            K_HELLO => {
                let hello = read_frame(&mut recv).await?.context("hello vazio")?;
                let hello = String::from_utf8_lossy(&hello).into_owned();
                let (nick, os) = hello.split_once('\n').unwrap_or((&hello, "?"));
                who = nick.to_string();
                println!("\n+ {nick} entrou ({os}, id {})", id.fmt_short());
                watch_paths(conn.clone(), who.clone(), t0, Default::default());
                write_frame(&mut send, my_nick.as_bytes()).await?;
                let (tx, mut rx) = mpsc::unbounded_channel::<String>();
                broadcast(&peers, Some(id), &format!("— {who} entrou —"));
                peers.lock().unwrap().insert(id, (who.clone(), tx));
                // saída do chat para este peer
                tokio::spawn(async move {
                    while let Some(m) = rx.recv().await {
                        if write_frame(&mut send, m.as_bytes()).await.is_err() {
                            break;
                        }
                    }
                });
                // entrada do chat deste peer
                let peers2 = peers.clone();
                let who2 = who.clone();
                tokio::spawn(async move {
                    while let Ok(Some(m)) = read_frame(&mut recv).await {
                        let line = format!("{who2}: {}", String::from_utf8_lossy(&m));
                        println!("{line}");
                        broadcast(&peers2, Some(id), &line);
                    }
                });
            }
            K_PING => {
                tokio::spawn(async move {
                    let mut b = [0u8; 8];
                    while recv.read_exact(&mut b).await.is_ok() {
                        if send.write_all(&b).await.is_err() {
                            break;
                        }
                    }
                });
            }
            K_DOWN => {
                let secs = recv.read_u32().await?.min(30);
                tokio::spawn(async move {
                    let chunk = vec![0x5Au8; 64 * 1024];
                    let end = Instant::now() + Duration::from_secs(secs as u64);
                    while Instant::now() < end {
                        if send.write_all(&chunk).await.is_err() {
                            return;
                        }
                    }
                    let _ = send.finish();
                });
            }
            K_UP => {
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 64 * 1024];
                    let mut total: u64 = 0;
                    while let Ok(Some(n)) = recv.read(&mut buf).await {
                        total += n as u64;
                    }
                    let _ = send.write_u64(total).await;
                    let _ = send.finish();
                });
            }
            K_REPORT => {
                let rep = read_frame(&mut recv).await?.unwrap_or_default();
                let rep = String::from_utf8_lossy(&rep).into_owned();
                println!("\n📋 Relatório de {who}:\n{rep}");
                let path = save_report(&who, &rep);
                println!("(salvo em {path})\n");
                let _ = send.finish();
            }
            k => bail!("tipo de stream desconhecido {k}"),
        }
    }
}

fn save_report(who: &str, rep: &str) -> String {
    let ts = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let safe: String = who.chars().filter(|c| c.is_alphanumeric()).collect();
    let name = format!("carillon-relatorio-{safe}-{ts}.txt");
    let path = std::env::current_dir().map(|d| d.join(&name)).unwrap_or(name.clone().into());
    match std::fs::write(&path, rep) {
        Ok(_) => path.display().to_string(),
        Err(e) => format!("(não salvou: {e})"),
    }
}

// ---------- join ----------

async fn join(ep: Endpoint, nick: String, code: &str) -> Result<()> {
    let invite = Invite::decode(code)?;
    println!("Sala de {} (id {})", invite.nick, invite.addr.id.fmt_short());
    println!("\nSua rede:\n{}", net_summary(&ep));

    print!("Conectando a {}… ", invite.nick);
    std::io::stdout().flush()?;
    let t0 = Instant::now();
    let conn = tokio::time::timeout(Duration::from_secs(30), ep.connect(invite.addr.clone(), ALPN))
        .await
        .context("tempo esgotado (30 s) — o host está online? firewall?")??;
    let t_connect = t0.elapsed();
    println!("conectado em {} ms", t_connect.as_millis());
    let first_direct: Arc<Mutex<Option<Duration>>> = Default::default();
    watch_paths(conn.clone(), invite.nick.clone(), t0, first_direct.clone());

    // hello + canal de chat
    let (mut chat_tx, mut chat_rx) = conn.open_bi().await?;
    chat_tx.write_u8(K_HELLO).await?;
    let os = format!("{} {}", std::env::consts::OS, std::env::consts::ARCH);
    write_frame(&mut chat_tx, format!("{nick}\n{os}").as_bytes()).await?;
    let host_nick = read_frame(&mut chat_rx).await?.context("host não respondeu")?;
    let host_nick = String::from_utf8_lossy(&host_nick).into_owned();

    // Espera um pouco para o hole punching tentar o caminho direto antes de medir.
    println!("\nAguardando o caminho direto (até 5 s)…");
    let t_wait = Instant::now();
    while first_direct.lock().unwrap().is_none() && t_wait.elapsed() < Duration::from_secs(5) {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    println!("\n① Latência (30 pings)…");
    let (pmin, pavg, pmax) = ping_test(&conn).await?;
    println!("   mín {pmin:.1} ms · média {pavg:.1} ms · máx {pmax:.1} ms");

    println!("② Pacotes de voz ({VOICE_PACKETS} × {VOICE_SIZE} bytes a cada 20 ms)…");
    let voice = voice_test(&conn).await?;
    println!("   {}", voice.line());

    println!("③ Download do host ({BULK_SECS} s)…");
    let down = down_test(&conn).await?;
    println!("   {down:.1} Mbit/s");
    println!("④ Upload para o host ({BULK_SECS} s)…");
    let up = up_test(&conn).await?;
    println!("   {up:.1} Mbit/s");

    let path = selected_path(&conn)
        .map(|(d, rtt, _)| format!("{d}, RTT QUIC {} ms", rtt.as_millis()))
        .unwrap_or_else(|| "?".into());
    let fd = *first_direct.lock().unwrap();
    let direct = match fd {
        Some(t) => format!("sim, após {:.1} s", t.as_secs_f32()),
        None => "não (ficou no relay)".into(),
    };
    let report = format!(
        "  Carillon probe v{VERSION}\n  {nick} ({os}) → {host_nick}\n\
         \n  Rede de {nick}:\n{}\
         \n  Conectou em: {} ms\n  Caminho direto: {direct}\n  Caminho final: {path}\n\
         \n  Ping: mín {pmin:.1} · média {pavg:.1} · máx {pmax:.1} ms\n  Voz: {}\n\
         \n  Download: {down:.1} Mbit/s\n  Upload: {up:.1} Mbit/s\n  Veredito: {}\n",
        net_summary(&ep),
        t_connect.as_millis(),
        voice.line(),
        verdict(pavg, &voice, fd.is_some()),
    );
    println!("\n📋 Relatório (o host também recebe uma cópia):\n{report}");
    let saved = save_report(&host_nick, &report);
    println!("(salvo em {saved})");
    {
        let (mut s, mut r) = conn.open_bi().await?;
        s.write_u8(K_REPORT).await?;
        write_frame(&mut s, report.as_bytes()).await?;
        s.finish()?;
        let _ = r.read_to_end(16).await;
    }

    println!("\n💬 Chat aberto com a sala. Digite e Enter para mandar; /sair para sair.\n");
    tokio::spawn(async move {
        while let Ok(Some(m)) = read_frame(&mut chat_rx).await {
            println!("{}", String::from_utf8_lossy(&m));
        }
        println!("— conexão com o host encerrada —");
    });
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    while let Some(l) = lines.next_line().await? {
        let l = l.trim();
        if l == "/sair" {
            break;
        }
        if l.is_empty() {
            continue;
        }
        if write_frame(&mut chat_tx, l.as_bytes()).await.is_err() {
            println!("(não enviou: conexão caiu)");
            break;
        }
    }
    // Fecha o stream de forma ordenada para a última mensagem chegar.
    let _ = chat_tx.finish();
    let _ = tokio::time::timeout(Duration::from_secs(2), chat_tx.stopped()).await;
    conn.close(0u32.into(), b"tchau");
    ep.close().await;
    Ok(())
}

fn verdict(ping: f64, v: &Voice, direct: bool) -> String {
    let mut s = String::new();
    s += if direct { "P2P direto ✔" } else { "só via relay (funciona, mas passa por terceiro)" };
    s += if ping < 80.0 && v.loss < 2.0 && v.jitter < 15.0 {
        " · voz deve ficar ótima"
    } else if ping < 180.0 && v.loss < 5.0 {
        " · voz aceitável"
    } else {
        " · voz vai sofrer"
    };
    s
}

async fn ping_test(conn: &Connection) -> Result<(f64, f64, f64)> {
    let (mut s, mut r) = conn.open_bi().await?;
    s.write_u8(K_PING).await?;
    let mut v = Vec::new();
    for i in 0u64..30 {
        let t = Instant::now();
        s.write_all(&i.to_be_bytes()).await?;
        let mut b = [0u8; 8];
        r.read_exact(&mut b).await?;
        v.push(t.elapsed().as_secs_f64() * 1000.0);
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    s.finish()?;
    // descarta o 1º (pode incluir abertura do stream)
    let v = &v[1..];
    let min = v.iter().cloned().fold(f64::MAX, f64::min);
    let max = v.iter().cloned().fold(0.0, f64::max);
    Ok((min, v.iter().sum::<f64>() / v.len() as f64, max))
}

struct Voice {
    loss: f64,
    jitter: f64,
    avg: f64,
    over_150: u32,
}

impl Voice {
    fn line(&self) -> String {
        format!(
            "perda {:.1}% · jitter {:.1} ms · ida-e-volta média {:.1} ms · {} atrasados >150 ms",
            self.loss, self.jitter, self.avg, self.over_150
        )
    }
}

async fn voice_test(conn: &Connection) -> Result<Voice> {
    if conn.max_datagram_size().is_none() {
        bail!("o caminho não suporta datagramas");
    }
    let t0 = Instant::now();
    let rtts: Arc<Mutex<HashMap<u32, f64>>> = Default::default();
    let rx = {
        let conn = conn.clone();
        let rtts = rtts.clone();
        tokio::spawn(async move {
            while let Ok(d) = conn.read_datagram().await {
                if d.len() < 12 {
                    continue;
                }
                let seq = u32::from_be_bytes(d[0..4].try_into().unwrap());
                let sent = u64::from_be_bytes(d[4..12].try_into().unwrap());
                let now = t0.elapsed().as_micros() as u64;
                rtts.lock().unwrap().insert(seq, now.saturating_sub(sent) as f64 / 1000.0);
            }
        })
    };
    let mut tick = tokio::time::interval(Duration::from_millis(20));
    for seq in 0..VOICE_PACKETS {
        tick.tick().await;
        let mut p = vec![0u8; VOICE_SIZE];
        p[0..4].copy_from_slice(&seq.to_be_bytes());
        p[4..12].copy_from_slice(&(t0.elapsed().as_micros() as u64).to_be_bytes());
        let _ = conn.send_datagram(Bytes::from(p));
    }
    tokio::time::sleep(Duration::from_millis(1000)).await;
    rx.abort();
    let m = rtts.lock().unwrap();
    let got = m.len() as f64;
    let mut seqs: Vec<_> = m.iter().collect();
    seqs.sort_by_key(|(k, _)| **k);
    let mut jit = 0.0;
    for w in seqs.windows(2) {
        jit += (w[1].1 - w[0].1).abs();
    }
    let n = seqs.len().max(2) as f64 - 1.0;
    Ok(Voice {
        loss: 100.0 * (1.0 - got / VOICE_PACKETS as f64),
        jitter: jit / n,
        avg: m.values().sum::<f64>() / got.max(1.0),
        over_150: m.values().filter(|v| **v > 150.0).count() as u32,
    })
}

async fn down_test(conn: &Connection) -> Result<f64> {
    let (mut s, mut r) = conn.open_bi().await?;
    s.write_u8(K_DOWN).await?;
    s.write_u32(BULK_SECS).await?;
    let t = Instant::now();
    let mut buf = vec![0u8; 64 * 1024];
    let mut total = 0u64;
    while let Some(n) = r.read(&mut buf).await? {
        total += n as u64;
    }
    Ok(total as f64 * 8.0 / t.elapsed().as_secs_f64() / 1e6)
}

async fn up_test(conn: &Connection) -> Result<f64> {
    let (mut s, mut r) = conn.open_bi().await?;
    s.write_u8(K_UP).await?;
    let chunk = vec![0xA5u8; 64 * 1024];
    let t = Instant::now();
    let end = t + Duration::from_secs(BULK_SECS as u64);
    while Instant::now() < end {
        s.write_all(&chunk).await?;
    }
    s.finish()?;
    let total = r.read_u64().await?;
    Ok(total as f64 * 8.0 / t.elapsed().as_secs_f64() / 1e6)
}
