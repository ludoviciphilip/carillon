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
const MSG_COLS: &str = "id, peer, outgoing, ts, body, file, file_path, status, deleted";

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
    })
}

impl Store {
    pub fn open(path: &Path) -> Result<Self> {
        let db = Connection::open(path).with_context(|| format!("abrindo {}", path.display()))?;
        db.execute_batch(SCHEMA)?;
        Ok(Store { db: Mutex::new(db) })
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

    /// Insere; `false` se a mensagem já existia (duplicata).
    pub fn insert_message(&self, m: &Message) -> Result<bool> {
        let db = self.db.lock().unwrap();
        let file = m.file.as_ref().map(postcard::to_stdvec).transpose()?;
        let n = db.execute(
            "INSERT OR IGNORE INTO messages (id, peer, outgoing, ts, body, file, file_path, status, deleted, seq)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, (SELECT COALESCE(MAX(seq), 0) + 1 FROM messages))",
            params![
                m.id.as_slice(),
                m.peer.as_bytes().as_slice(),
                m.outgoing as i64,
                m.ts,
                m.body,
                file,
                m.file_path,
                if m.status == MsgStatus::Delivered { 2 } else { 0 },
                m.deleted as i64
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
