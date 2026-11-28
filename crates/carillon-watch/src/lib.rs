//! Assistir junto: toca um vídeo do YouTube dentro do Carillon, sincronizado com a sala.
//!
//! Cada um baixa e toca o vídeo no próprio PC (qualidade cheia, nada passa pela conexão
//! dos amigos); a rede só combina "qual vídeo, tocando/pausado, em que ponto".
//! Vídeo = H.264 do DASH (MP4 fragmentado) decodificado pelo OpenH264; áudio = Opus do
//! DASH (WebM) decodificado aqui e entregue em PCM ao mixer da voz.

pub mod fmp4;
pub mod innertube;
pub mod webm;
pub mod player;
pub mod search;

pub use player::{AudioOut, Frame, Player, Resolved, Status, init, parse_id, resolve};
