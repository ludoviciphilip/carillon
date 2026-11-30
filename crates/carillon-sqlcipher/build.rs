use std::env;

/// A mesma configuração do libtomcrypt para o SQLCipher e para o próprio libtomcrypt
/// (os tamanhos das structs têm que bater). Só o que o SQLCipher usa.
const LTC: &[(&str, Option<&str>)] = &[
    ("LTC_NOTHING", None),
    ("LTC_RIJNDAEL", None),
    ("LTC_CBC_MODE", None),
    ("LTC_SHA1", None),
    ("LTC_SHA256", None),
    ("LTC_SHA512", None),
    ("LTC_HASH_HELPERS", None),
    ("LTC_HMAC", None),
    ("LTC_FORTUNA", None),
    ("LTC_PKCS_5", None),
    ("LTC_RNG_GET_BYTES", None),
    ("LTC_PRNG_ENABLE_LTC_RNG", None),
    ("LTC_NO_TEST", None),
    ("LTC_NO_FILE", None),
    ("LTC_NO_ASM", None),
    ("LTC_NO_MATH", None),
    ("LTC_CLEAN_STACK", None),
    ("ARGTYPE", Some("4")),
];

/// As mesmas opções do SQLite que o libsqlite3-sys usa no modo `bundled`.
const SQLITE: &[(&str, Option<&str>)] = &[
    ("SQLITE_CORE", None),
    ("SQLITE_DEFAULT_FOREIGN_KEYS", Some("1")),
    ("SQLITE_ENABLE_API_ARMOR", None),
    ("SQLITE_ENABLE_COLUMN_METADATA", None),
    ("SQLITE_ENABLE_DBSTAT_VTAB", None),
    ("SQLITE_ENABLE_FTS3", None),
    ("SQLITE_ENABLE_FTS3_PARENTHESIS", None),
    ("SQLITE_ENABLE_FTS5", None),
    ("SQLITE_ENABLE_JSON1", None),
    ("SQLITE_ENABLE_RTREE", None),
    ("SQLITE_ENABLE_STAT4", None),
    ("SQLITE_SOUNDEX", None),
    ("SQLITE_THREADSAFE", Some("1")),
    ("SQLITE_USE_URI", None),
    ("HAVE_USLEEP", Some("1")),
    ("HAVE_ISNAN", None),
    ("_POSIX_THREAD_SAFE_FUNCTIONS", None),
    ("SQLITE_HAS_CODEC", None),
    ("SQLITE_TEMP_STORE", Some("2")),
    ("SQLITE_EXTRA_INIT", Some("sqlcipher_extra_init")),
    ("SQLITE_EXTRA_SHUTDOWN", Some("sqlcipher_extra_shutdown")),
    ("SQLCIPHER_CRYPTO_LIBTOMCRYPT", Some("1")),
    ("HAVE_STDINT_H", Some("1")),
];

fn base() -> cc::Build {
    let dir = sqlcipher_src::source_dir();
    let mut b = cc::Build::new();
    b.include(dir).include(dir.join(sqlcipher_src::LIBTOMCRYPT_INCLUDE_DIR)).warnings(false).opt_level(2);
    for (k, v) in LTC {
        b.define(k, *v);
    }
    b
}

fn main() {
    let dir = sqlcipher_src::source_dir();
    println!("cargo:rerun-if-changed=build.rs");

    let mut ltc = base();
    if env::var("TARGET").unwrap().contains("msvc") {
        // o rng_get_bytes usa CryptGenRandom: o pedido do advapi32 vai dentro do próprio objeto
        // (vale mesmo quando o rlib deste crate não entra no link)
        let h = std::path::Path::new(&env::var("OUT_DIR").unwrap()).join("carillon_advapi.h");
        std::fs::write(&h, "#pragma comment(lib, \"advapi32.lib\")\n").unwrap();
        ltc.flag(format!("/FI{}", h.display()));
    }
    ltc.define("LTC_SOURCE", None).files(sqlcipher_src::LIBTOMCRYPT_SOURCES.iter().map(|s| dir.join(s)));
    // os objetos do libtomcrypt vão para o MESMO arquivo: é só a `sqlcipher` que o rusqlite
    // pede ao linker (o rlib deste crate, sem símbolos, pode nem entrar no link)
    let objs = ltc.compile_intermediates();

    let mut sql = base();
    for (k, v) in SQLITE {
        sql.define(k, *v);
    }
    sql.file(dir.join(sqlcipher_src::SOURCE_FILE)).objects(objs);
    // o rusqlite pede `-l sqlcipher`: o nome do arquivo tem que ser esse
    sql.compile("sqlcipher");

    let target = env::var("TARGET").unwrap();
    if target.contains("windows") {
        // rng_get_bytes usa CryptGenRandom
        println!("cargo:rustc-link-lib=advapi32");
    }
}
