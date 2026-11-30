//! Só existe para compilar e linkar o SQLCipher (veja o build.rs). O rusqlite, com a feature
//! `sqlcipher`, pede `-l sqlcipher` ao linker, e é esta biblioteca que ele encontra.
//!
//! Por que não `bundled-sqlcipher-vendored-openssl`: o OpenSSL não compila para o Windows
//! (MSVC) a partir do Linux. O libtomcrypt é C puro e compila em qualquer lugar.
#![no_std]

/// Chamar uma vez (o `Store` chama ao abrir) garante que este crate entra no link, e com
/// ele as bibliotecas de sistema do build.rs (advapi32 no Windows).
#[inline(never)]
pub fn ensure_linked() {}
