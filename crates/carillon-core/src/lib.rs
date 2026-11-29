//! Núcleo do Carillon: rede P2P (iroh), identidade, armazenamento e protocolo.

pub mod backup;
pub mod code;
pub mod guild;
pub mod identity;
pub mod node;
pub mod proto;
pub mod release;
pub mod store;

pub use iroh::EndpointId;
pub use identity::{UserId, check_positions, new_phrase, normalize_phrase};
pub use node::{Config, Event, Live, MediaKind, Node, PARTY_QUEUE_MAX, Party, PartyItem, PartyKind, PartyState, PartyVideo, Participant, Room, ScreenInfo, ScreenSink, SendReport, VoiceSink, VoiceState, is_image, make_avatar, MAX_AVATAR};
pub use proto::{FileMeta, MsgId};
pub use store::{Friend, FriendState, Message, MsgStatus};
