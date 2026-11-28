//! Núcleo do Carillon: rede P2P (iroh), armazenamento e protocolo.

pub mod code;
pub mod node;
pub mod proto;
pub mod store;

pub use iroh::EndpointId;
pub use node::{Config, Event, Node, is_image, make_avatar};
pub use proto::{FileMeta, MsgId};
pub use store::{Friend, FriendState, Message, MsgStatus};
