//! Armazenamento local (SQLite): perfil, amigos e mensagens.

use std::{path::Path, sync::Mutex};

use anyhow::{Context, Result};
use iroh::EndpointId;
use rusqlite::{Connection, OptionalExtension, params};

use crate::proto::{FileMeta, MsgId};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FriendState {
    /// Amigos de fato.
    Friend,
    /// A pessoa me mandou pedido; falta eu aceitar.
    Incoming,
    /// Eu mandei pedido; falta a pessoa aceitar.
    Outgoing,
}

impl FriendState {
    fn as_str(self) -> &'static str {
        match self {
            FriendState::Friend => "friend",
            FriendState::Incoming => "incoming",
            FriendState::Outgoing => "outgoing",
        }
    }
    fn parse(s: &str) -> Self {
        match s {
            "incoming" => FriendState::Incoming,
            "outgoing" => FriendState::Outgoing,
            _ => FriendState::Friend,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Friend {
    pub id: EndpointId,
    pub nick: String,
    pub avatar: Vec<u8>,
    pub state: FriendState,
    /// Último código conhecido (endereços diretos/relay de quando foi adicionado).
    pub code: Option<String>,
    pub added: i64,
    pub last_seen: i64,
    pub unread: u32,
    pub last_activity: i64,
}

#[derive(Debug, Clone)]
pub struct Device {
    pub device: EndpointId,
    pub user: Option<EndpointId>,
    pub name: String,
    pub code: Option<String>,
    pub issued_at: i64,
    pub last_seen: i64,
}

fn device_from_row(r: &rusqlite::Row) -> rusqlite::Result<Device> {
    let user: Option<Vec<u8>> = r.get(1)?;
    Ok(Device {
        device: id_from(r.get(0)?)?,
        user: user.map(id_from).transpose()?,
        name: r.get(2)?,
        code: r.get(3)?,
        issued_at: r.get(4)?,
        last_seen: r.get(5)?,
    })
}

const DEVICE_COLS: &str = "device, user, name, code, issued_at, last_seen";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MsgStatus {
    /// Ainda não confirmada pelo outro lado.
    Pending,
    /// O outro lado confirmou que recebeu.
    Delivered,
}

#[derive(Debug, Clone)]
pub struct Message {
    pub id: MsgId,
    pub peer: EndpointId,
    pub outgoing: bool,
    pub ts: i64,
    pub body: String,
    pub file: Option<FileMeta>,
    /// Caminho local do arquivo (original de quem enviou / cópia baixada).
    pub file_path: Option<String>,
    pub status: MsgStatus,
    pub deleted: bool,
    /// Resposta a outra mensagem da conversa.
    pub reply: Option<MsgId>,
}

pub struct Store {
    db: Mutex<Connection>,
}

const SCHEMA: &str = "
PRAGMA journal_mode = WAL;
PRAGMA synchronous = NORMAL;
CREATE TABLE IF NOT EXISTS kv (k TEXT PRIMARY KEY, v BLOB);
CREATE TABLE IF NOT EXISTS friends (
    id BLOB PRIMARY KEY,
    nick TEXT NOT NULL,
    avatar BLOB NOT NULL DEFAULT x'',
    state TEXT NOT NULL,
    code TEXT,
    added INTEGER NOT NULL,
    last_seen INTEGER NOT NULL DEFAULT 0,
    unread INTEGER NOT NULL DEFAULT 0,
    last_activity INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS messages (
    id BLOB PRIMARY KEY,
    peer BLOB NOT NULL,
    outgoing INTEGER NOT NULL,
    ts INTEGER NOT NULL,
    body TEXT NOT NULL,
    file BLOB,
    file_path TEXT,
    status INTEGER NOT NULL,
    deleted INTEGER NOT NULL DEFAULT 0,
    seq INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS messages_peer_ts ON messages (peer, ts, seq);
CREATE TABLE IF NOT EXISTS devices (
    device BLOB PRIMARY KEY,
    user BLOB,
    name TEXT NOT NULL DEFAULT '',
    code TEXT,
    issued_at INTEGER NOT NULL DEFAULT 0,
    last_seen INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS devices_user ON devices (user);
CREATE TABLE IF NOT EXISTS delivery (
    msg BLOB NOT NULL,
    device BLOB NOT NULL,
    delivered INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (msg, device)
);
";

fn id_from(b: Vec<u8>) -> rusqlite::Result<EndpointId> {
    let arr: [u8; 32] = b
        .try_into()
        .map_err(|_| rusqlite::Error::InvalidColumnType(0, "id".into(), rusqlite::types::Type::Blob))?;
    EndpointId::from_bytes(&arr)
        .map_err(|_| rusqlite::Error::InvalidColumnType(0, "id".into(), rusqlite::types::Type::Blob))
}

fn friend_from_row(r: &rusqlite::Row) -> rusqlite::Result<Friend> {
    Ok(Friend {
        id: id_from(r.get(0)?)?,
        nick: r.get(1)?,
        avatar: r.get(2)?,
        state: FriendState::parse(&r.get::<_, String>(3)?),
        code: r.get(4)?,
        added: r.get(5)?,
        last_seen: r.get(6)?,
        unread: r.get(7)?,
        last_activity: r.get(8)?,
    })
}

const FRIEND_COLS: &str = "id, nick, avatar, state, code, added, last_seen, unread, last_activity";
const MSG_COLS: &str = "id, peer, outgoing, ts, body, file, file_path, status, deleted, reply";

fn msg_from_row(r: &rusqlite::Row) -> rusqlite::Result<Message> {
    let id: Vec<u8> = r.get(0)?;
    let file: Option<Vec<u8>> = r.get(5)?;
    Ok(Message {
        id: id.try_into().unwrap_or([0; 16]),
        peer: id_from(r.get(1)?)?,
        outgoing: r.get::<_, i64>(2)? != 0,
        ts: r.get(3)?,
        body: r.get(4)?,
        file: file.and_then(|f| postcard::from_bytes(&f).ok()),
        file_path: r.get(6)?,
        status: if r.get::<_, i64>(7)? >= 2 { MsgStatus::Delivered } else { MsgStatus::Pending },
        deleted: r.get::<_, i64>(8)? != 0,
        reply: r.get::<_, Option<Vec<u8>>>(9)?.and_then(|v| v.try_into().ok()),
    })
}

/// Banco antigo (ou vindo de um backup) ainda em texto puro: cifra no lugar.
fn encrypt_if_plain(path: &Path, key: &crate::dbkey::Key) -> Result<bool> {
    let Ok(mut f) = std::fs::File::open(path) else { return Ok(false) };
    let mut head = [0u8; 16];
    use std::io::Read;
    if f.read_exact(&mut head).is_err() || &head != b"SQLite format 3\0" {
        return Ok(false);
    }
    drop(f);
    let enc = path.with_extension("db-cifrando");
    let _ = std::fs::remove_file(&enc);
    {
        let plain = Connection::open(path).with_context(|| format!("abrindo {}", path.display()))?;
        let _ = plain.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);");
        let p = crate::dbkey::pragma(key);
        plain.execute("ATTACH DATABASE ?1 AS enc KEY ?2", params![enc.to_string_lossy(), p.as_str()])?;
        plain.query_row("SELECT sqlcipher_export('enc')", [], |_| Ok(()))?;
        let uv: i64 = plain.query_row("PRAGMA main.user_version", [], |r| r.get(0))?;
        plain.execute_batch(&format!("PRAGMA enc.user_version = {uv};"))?;
        plain.execute("DETACH DATABASE enc", [])?;
        // confere antes de apagar o original
        let n_plain: i64 = plain.query_row("SELECT count(*) FROM sqlite_master", [], |r| r.get(0))?;
        let c = Connection::open(&enc)?;
        c.pragma_update(None, "key", p.as_str())?;
        let n_enc: i64 = c.query_row("SELECT count(*) FROM sqlite_master", [], |r| r.get(0))?;
        anyhow::ensure!(n_plain == n_enc, "a cópia cifrada ficou diferente ({n_plain} ≠ {n_enc} tabelas)");
    }
    // apaga o texto puro (sobrescreve antes; em SSD não há garantia, mas ajuda)
    if let Ok(len) = std::fs::metadata(path).map(|m| m.len()) {
        let _ = std::fs::write(path, vec![0u8; len as usize]);
    }
    for ext in ["db-wal", "db-shm"] {
        let _ = std::fs::remove_file(path.with_extension(ext));
    }
    std::fs::rename(&enc, path)?;
    tracing::info!("banco cifrado (SQLCipher)");
    Ok(true)
}

impl Store {
    /// Abre o banco cifrado com `key` (cifra antes, se ainda for texto puro).
    pub fn open(path: &Path, key: &crate::dbkey::Key) -> Result<Self> {
        carillon_sqlcipher::ensure_linked();
        encrypt_if_plain(path, key).context("cifrando o banco local")?;
        let db = Connection::open(path).with_context(|| format!("abrindo {}", path.display()))?;
        db.pragma_update(None, "key", crate::dbkey::pragma(key).as_str())?;
        db.query_row("SELECT count(*) FROM sqlite_master", [], |_| Ok(()))
            .context("o banco local não abre com esta chave")?;
        db.execute_batch(SCHEMA)?;
        db.execute_batch(crate::guild::SCHEMA)?;
        db.execute_batch("CREATE TABLE IF NOT EXISTS revocations (user BLOB PRIMARY KEY, not_before INTEGER NOT NULL);")?;
        // colunas novas em bancos antigos
        let _ = db.execute("ALTER TABLE friends ADD COLUMN not_before INTEGER NOT NULL DEFAULT 0", []);
        let _ = db.execute("ALTER TABLE messages ADD COLUMN reply BLOB", []);
        // amizades da fase 1 (chave = aparelho): vira um aparelho sem conta
        // conhecida; a conta é descoberta no próximo Hello e migrada.
        db.execute(
            "INSERT OR IGNORE INTO devices (device, user, code)
             SELECT id, NULL, code FROM friends
             WHERE NOT EXISTS (SELECT 1 FROM devices d WHERE d.user = friends.id)",
            [],
        )?;
        Ok(Store { db: Mutex::new(db) })
    }

    pub(crate) fn db(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.db.lock().unwrap()
    }

    pub fn kv_get(&self, k: &str) -> Result<Option<Vec<u8>>> {
        let db = self.db.lock().unwrap();
        Ok(db.query_row("SELECT v FROM kv WHERE k = ?1", [k], |r| r.get(0)).optional()?)
    }

    pub fn kv_set(&self, k: &str, v: &[u8]) -> Result<()> {
        let db = self.db.lock().unwrap();
        db.execute("INSERT OR REPLACE INTO kv (k, v) VALUES (?1, ?2)", params![k, v])?;
        Ok(())
    }

    pub fn friends(&self) -> Result<Vec<Friend>> {
        let db = self.db.lock().unwrap();
        let mut st = db.prepare(&format!(
            "SELECT {FRIEND_COLS} FROM friends ORDER BY last_activity DESC, nick COLLATE NOCASE"
        ))?;
        let v = st.query_map([], friend_from_row)?.collect::<rusqlite::Result<_>>()?;
        Ok(v)
    }

    pub fn friend(&self, id: &EndpointId) -> Result<Option<Friend>> {
        let db = self.db.lock().unwrap();
        Ok(db
            .query_row(
                &format!("SELECT {FRIEND_COLS} FROM friends WHERE id = ?1"),
                [id.as_bytes().as_slice()],
                friend_from_row,
            )
            .optional()?)
    }

    /// Cria ou atualiza um contato. Não rebaixa `Friend` para pedido.
    pub fn upsert_friend(
        &self,
        id: &EndpointId,
        nick: &str,
        state: FriendState,
        code: Option<&str>,
    ) -> Result<()> {
        let db = self.db.lock().unwrap();
        let now = now_ms();
        db.execute(
            "INSERT INTO friends (id, nick, state, code, added, last_activity) VALUES (?1, ?2, ?3, ?4, ?5, ?5)
             ON CONFLICT(id) DO UPDATE SET
               state = CASE WHEN friends.state = 'friend' THEN 'friend' ELSE excluded.state END,
               code = COALESCE(excluded.code, friends.code)",
            params![id.as_bytes().as_slice(), nick, state.as_str(), code, now],
        )?;
        Ok(())
    }

    pub fn set_friend_state(&self, id: &EndpointId, state: FriendState) -> Result<()> {
        let db = self.db.lock().unwrap();
        db.execute(
            "UPDATE friends SET state = ?2, last_activity = ?3 WHERE id = ?1",
            params![id.as_bytes().as_slice(), state.as_str(), now_ms()],
        )?;
        Ok(())
    }

    pub fn set_friend_profile(&self, id: &EndpointId, nick: &str, avatar: &[u8]) -> Result<()> {
        let db = self.db.lock().unwrap();
        db.execute(
            "UPDATE friends SET nick = ?2, avatar = ?3 WHERE id = ?1",
            params![id.as_bytes().as_slice(), nick, avatar],
        )?;
        Ok(())
    }

    pub fn set_friend_code(&self, id: &EndpointId, code: &str) -> Result<()> {
        let db = self.db.lock().unwrap();
        db.execute("UPDATE friends SET code = ?2 WHERE id = ?1", params![id.as_bytes().as_slice(), code])?;
        Ok(())
    }

    // ---------- aparelhos ----------

    pub fn device(&self, device: &EndpointId) -> Result<Option<Device>> {
        let db = self.db.lock().unwrap();
        Ok(db
            .query_row(
                &format!("SELECT {DEVICE_COLS} FROM devices WHERE device = ?1"),
                [device.as_bytes().as_slice()],
                device_from_row,
            )
            .optional()?)
    }

    pub fn devices_of(&self, user: &EndpointId) -> Result<Vec<Device>> {
        let db = self.db.lock().unwrap();
        let mut st = db.prepare(&format!(
            "SELECT {DEVICE_COLS} FROM devices d WHERE user = ?1
             AND issued_at >= (SELECT COALESCE(MAX(not_before), 0) FROM friends WHERE id = ?1)
             ORDER BY last_seen DESC"
        ))?;
        let v = st.query_map([user.as_bytes().as_slice()], device_from_row)?.collect::<rusqlite::Result<_>>()?;
        Ok(v)
    }

    /// Aparelhos de amizades antigas cuja conta ainda não conhecemos.
    pub fn unresolved_devices(&self) -> Result<Vec<Device>> {
        let db = self.db.lock().unwrap();
        let mut st = db.prepare(&format!("SELECT {DEVICE_COLS} FROM devices WHERE user IS NULL"))?;
        let v = st.query_map([], device_from_row)?.collect::<rusqlite::Result<_>>()?;
        Ok(v)
    }

    /// Registra/atualiza um aparelho. Campos `None` mantêm o valor antigo.
    pub fn upsert_device(
        &self,
        device: &EndpointId,
        user: Option<&EndpointId>,
        name: Option<&str>,
        code: Option<&str>,
        issued_at: Option<i64>,
    ) -> Result<bool> {
        let db = self.db.lock().unwrap();
        let existed: bool = db
            .query_row("SELECT 1 FROM devices WHERE device = ?1", [device.as_bytes().as_slice()], |_| Ok(()))
            .optional()?
            .is_some();
        db.execute(
            "INSERT INTO devices (device, user, name, code, issued_at, last_seen)
             VALUES (?1, ?2, COALESCE(?3, ''), ?4, COALESCE(?5, 0), 0)
             ON CONFLICT(device) DO UPDATE SET
               user = COALESCE(excluded.user, devices.user),
               name = COALESCE(?3, devices.name),
               code = COALESCE(excluded.code, devices.code),
               issued_at = COALESCE(?5, devices.issued_at)",
            params![
                device.as_bytes().as_slice(),
                user.map(|u| u.as_bytes().to_vec()),
                name,
                code,
                issued_at
            ],
        )?;
        Ok(!existed)
    }

    pub fn touch_device(&self, device: &EndpointId) -> Result<()> {
        let db = self.db.lock().unwrap();
        db.execute(
            "UPDATE devices SET last_seen = ?2 WHERE device = ?1",
            params![device.as_bytes().as_slice(), now_ms()],
        )?;
        Ok(())
    }

    pub fn remove_unresolved_device(&self, device: &EndpointId) -> Result<()> {
        let db = self.db.lock().unwrap();
        db.execute("DELETE FROM devices WHERE device = ?1 AND user IS NULL", [device.as_bytes().as_slice()])?;
        Ok(())
    }

    /// Amizade antiga (chave = aparelho) passa a ser da conta `user`.
    pub fn migrate_peer(&self, device: &EndpointId, user: &EndpointId) -> Result<()> {
        let mut db = self.db.lock().unwrap();
        let tx = db.transaction()?;
        let (d, u) = (device.as_bytes().as_slice(), user.as_bytes().as_slice());
        let has_user: bool =
            tx.query_row("SELECT 1 FROM friends WHERE id = ?1", [u], |_| Ok(())).optional()?.is_some();
        if has_user {
            tx.execute("DELETE FROM friends WHERE id = ?1", [d])?;
        } else {
            tx.execute("UPDATE friends SET id = ?2 WHERE id = ?1", params![d, u])?;
        }
        tx.execute("UPDATE messages SET peer = ?2 WHERE peer = ?1", params![d, u])?;
        tx.execute("UPDATE devices SET user = ?2 WHERE device = ?1", params![d, u])?;
        // mensagens que estavam na fila para esse aparelho continuam na fila
        tx.execute(
            "INSERT OR IGNORE INTO delivery (msg, device, delivered)
             SELECT id, ?1, 0 FROM messages WHERE peer = ?2 AND outgoing = 1 AND status < 2",
            params![d, u],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Guarda a revogação mais recente da conta.
    pub fn set_not_before(&self, user: &EndpointId, not_before: i64) -> Result<()> {
        let db = self.db.lock().unwrap();
        db.execute(
            "UPDATE friends SET not_before = MAX(not_before, ?2) WHERE id = ?1",
            params![user.as_bytes().as_slice(), not_before],
        )?;
        db.execute(
            "INSERT INTO revocations (user, not_before) VALUES (?1, ?2)
             ON CONFLICT(user) DO UPDATE SET not_before = MAX(revocations.not_before, excluded.not_before)",
            params![user.as_bytes().as_slice(), not_before],
        )?;
        Ok(())
    }

    /// Certificados emitidos antes disto não valem (vale para amigos e membros de servidores).
    pub fn not_before(&self, user: &EndpointId) -> Result<i64> {
        let db = self.db.lock().unwrap();
        let f: i64 = db
            .query_row("SELECT not_before FROM friends WHERE id = ?1", [user.as_bytes().as_slice()], |r| r.get(0))
            .optional()?
            .unwrap_or(0);
        let r: i64 = db
            .query_row("SELECT not_before FROM revocations WHERE user = ?1", [user.as_bytes().as_slice()], |r| r.get(0))
            .optional()?
            .unwrap_or(0);
        Ok(f.max(r))
    }

    // ---------- entrega por aparelho ----------

    pub fn add_delivery(&self, msg: &MsgId, devices: &[EndpointId]) -> Result<()> {
        let db = self.db.lock().unwrap();
        for d in devices {
            db.execute(
                "INSERT OR REPLACE INTO delivery (msg, device, delivered) VALUES (?1, ?2, 0)",
                params![msg.as_slice(), d.as_bytes().as_slice()],
            )?;
        }
        Ok(())
    }

    /// O que ainda falta entregar a este aparelho.
    pub fn pending_for_device(&self, device: &EndpointId) -> Result<Vec<Message>> {
        let db = self.db.lock().unwrap();
        let mut st = db.prepare(&format!(
            "SELECT {} FROM messages m JOIN delivery d ON d.msg = m.id
             WHERE d.device = ?1 AND d.delivered = 0 ORDER BY m.ts, m.seq",
            MSG_COLS.split(", ").map(|c| format!("m.{c}")).collect::<Vec<_>>().join(", ")
        ))?;
        let v = st.query_map([device.as_bytes().as_slice()], msg_from_row)?.collect::<rusqlite::Result<_>>()?;
        Ok(v)
    }

    pub fn mark_delivered(&self, msg: &MsgId, device: &EndpointId) -> Result<()> {
        let db = self.db.lock().unwrap();
        db.execute(
            "INSERT OR REPLACE INTO delivery (msg, device, delivered) VALUES (?1, ?2, 1)",
            params![msg.as_slice(), device.as_bytes().as_slice()],
        )?;
        db.execute("UPDATE messages SET status = 2 WHERE id = ?1", [msg.as_slice()])?;
        Ok(())
    }

    pub fn count_messages(&self, peer: &EndpointId) -> Result<u64> {
        let db = self.db.lock().unwrap();
        Ok(db.query_row("SELECT COUNT(*) FROM messages WHERE peer = ?1", [peer.as_bytes().as_slice()], |r| {
            r.get::<_, i64>(0)
        })? as u64)
    }

    /// Cópia consistente do banco (para backup).
    pub fn snapshot(&self, dest: &Path) -> Result<()> {
        let db = self.db.lock().unwrap();
        let _ = std::fs::remove_file(dest);
        // em texto puro: o backup vai para outro aparelho (outra chave) e já é cifrado
        // inteiro com a senha do backup
        db.execute("ATTACH DATABASE ?1 AS plain KEY ''", [dest.to_string_lossy()])?;
        let r = db.query_row("SELECT sqlcipher_export('plain')", [], |_| Ok(()));
        let uv: i64 = db.query_row("PRAGMA main.user_version", [], |r| r.get(0)).unwrap_or(0);
        let _ = db.execute_batch(&format!("PRAGMA plain.user_version = {uv};"));
        db.execute("DETACH DATABASE plain", [])?;
        r?;
        Ok(())
    }

    pub fn touch_seen(&self, id: &EndpointId) -> Result<()> {
        let db = self.db.lock().unwrap();
        db.execute(
            "UPDATE friends SET last_seen = ?2 WHERE id = ?1",
            params![id.as_bytes().as_slice(), now_ms()],
        )?;
        Ok(())
    }

    pub fn remove_friend(&self, id: &EndpointId) -> Result<()> {
        let db = self.db.lock().unwrap();
        db.execute("DELETE FROM friends WHERE id = ?1", [id.as_bytes().as_slice()])?;
        Ok(())
    }

    pub fn add_unread(&self, id: &EndpointId) -> Result<()> {
        let db = self.db.lock().unwrap();
        db.execute(
            "UPDATE friends SET unread = unread + 1 WHERE id = ?1",
            [id.as_bytes().as_slice()],
        )?;
        Ok(())
    }

    pub fn clear_unread(&self, id: &EndpointId) -> Result<()> {
        let db = self.db.lock().unwrap();
        db.execute("UPDATE friends SET unread = 0 WHERE id = ?1", [id.as_bytes().as_slice()])?;
        Ok(())
    }

    /// Marca a mensagem `id` (de `peer`) como resposta a `reply`.
    pub fn set_reply(&self, id: &MsgId, peer: &EndpointId, reply: &MsgId) -> Result<bool> {
        let db = self.db.lock().unwrap();
        let n = db.execute(
            "UPDATE messages SET reply = ?3 WHERE id = ?1 AND peer = ?2 AND reply IS NULL",
            params![id.as_slice(), peer.as_bytes().as_slice(), reply.as_slice()],
        )?;
        Ok(n > 0)
    }

    /// Insere; `false` se a mensagem já existia (duplicata).
    pub fn insert_message(&self, m: &Message) -> Result<bool> {
        let db = self.db.lock().unwrap();
        let file = m.file.as_ref().map(postcard::to_stdvec).transpose()?;
        let n = db.execute(
            "INSERT OR IGNORE INTO messages (id, peer, outgoing, ts, body, file, file_path, status, deleted, reply, seq)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, (SELECT COALESCE(MAX(seq), 0) + 1 FROM messages))",
            params![
                m.id.as_slice(),
                m.peer.as_bytes().as_slice(),
                m.outgoing as i64,
                m.ts,
                m.body,
                file,
                m.file_path,
                if m.status == MsgStatus::Delivered { 2 } else { 0 },
                m.deleted as i64,
                m.reply.as_ref().map(|r| r.as_slice())
            ],
        )?;
        if n > 0 {
            db.execute(
                "UPDATE friends SET last_activity = MAX(last_activity, ?2) WHERE id = ?1",
                params![m.peer.as_bytes().as_slice(), now_ms()],
            )?;
        }
        Ok(n > 0)
    }

    /// Últimas `limit` mensagens com o par, em ordem cronológica.
    pub fn messages(&self, peer: &EndpointId, limit: usize) -> Result<Vec<Message>> {
        let db = self.db.lock().unwrap();
        let mut st = db.prepare(&format!(
            "SELECT {MSG_COLS} FROM messages WHERE peer = ?1 ORDER BY ts DESC, seq DESC LIMIT ?2"
        ))?;
        let mut v: Vec<Message> = st
            .query_map(params![peer.as_bytes().as_slice(), limit as i64], msg_from_row)?
            .collect::<rusqlite::Result<_>>()?;
        v.reverse();
        Ok(v)
    }

    pub fn message(&self, id: &MsgId) -> Result<Option<Message>> {
        let db = self.db.lock().unwrap();
        Ok(db
            .query_row(
                &format!("SELECT {MSG_COLS} FROM messages WHERE id = ?1"),
                [id.as_slice()],
                msg_from_row,
            )
            .optional()?)
    }

    /// Mensagens minhas para `peer` ainda sem confirmação (inclui apagadas,
    /// que viram pedidos de apagar).
    pub fn pending_for(&self, peer: &EndpointId) -> Result<Vec<Message>> {
        let db = self.db.lock().unwrap();
        let mut st = db.prepare(&format!(
            "SELECT {MSG_COLS} FROM messages WHERE peer = ?1 AND outgoing = 1 AND status < 2 ORDER BY ts, seq"
        ))?;
        let v = st
            .query_map([peer.as_bytes().as_slice()], msg_from_row)?
            .collect::<rusqlite::Result<_>>()?;
        Ok(v)
    }

    pub fn set_delivered(&self, id: &MsgId) -> Result<()> {
        let db = self.db.lock().unwrap();
        db.execute("UPDATE messages SET status = 2 WHERE id = ?1", [id.as_slice()])?;
        Ok(())
    }

    /// Marca como apagada e limpa o conteúdo. Mensagens minhas voltam a
    /// pendente para o pedido de apagar ser entregue.
    pub fn mark_deleted(&self, id: &MsgId) -> Result<()> {
        let db = self.db.lock().unwrap();
        db.execute("UPDATE delivery SET delivered = 0 WHERE msg = ?1", [id.as_slice()])?;
        db.execute(
            "UPDATE messages SET deleted = 1, body = '', file = NULL,
               status = CASE WHEN outgoing = 1 THEN 0 ELSE status END
             WHERE id = ?1",
            [id.as_slice()],
        )?;
        Ok(())
    }

    pub fn set_file_path(&self, id: &MsgId, path: &str) -> Result<()> {
        let db = self.db.lock().unwrap();
        db.execute("UPDATE messages SET file_path = ?2 WHERE id = ?1", params![id.as_slice(), path])?;
        Ok(())
    }
}

pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}
