//! Código de amizade: `CAR` + Crockford base32 de um blob binário versionado
//! com CRC16.
//!
//! v2: conta (chave pública da mestra), aparelho, endereços diretos, relay
//! (só se for um relay próprio; os da n0 são achados pelo ID) e apelido.
//! v1 (fase 0/1, sem conta) ainda é lido para migrar amizades antigas.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use anyhow::{Result, bail, ensure};
use iroh::{EndpointAddr, EndpointId, PublicKey, RelayUrl, TransportAddr};

use crate::identity::UserId;

const PREFIX: &str = "CAR";
const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

#[derive(Debug, Clone)]
pub struct Invite {
    /// Aparelho + como alcançá-lo.
    pub addr: EndpointAddr,
    /// Conta dona do aparelho (`None` em códigos v1).
    pub user: Option<UserId>,
    pub nick: String,
}

fn is_n0_relay(u: &RelayUrl) -> bool {
    u.host_str().is_some_and(|h| h.trim_end_matches('.').ends_with(".iroh.link"))
}

impl Invite {
    pub fn encode(&self) -> String {
        let mut b = vec![2u8];
        self.write(&mut b);
        let crc = crc16(&b);
        b.extend_from_slice(&crc.to_be_bytes());
        format!("{PREFIX}{}", base32_encode(&b))
    }

    /// Corpo binário (sem versão nem CRC), também usado dentro do convite de servidor.
    fn write(&self, b: &mut Vec<u8>) {
        b.extend_from_slice(self.addr.id.as_bytes());
        match &self.user {
            Some(u) => b.extend_from_slice(u.as_bytes()),
            None => b.extend_from_slice(&[0u8; 32]),
        }
        let relay = self
            .addr
            .relay_urls()
            .find(|u| !is_n0_relay(u))
            .map(|u| u.to_string())
            .unwrap_or_default();
        let relay = relay.as_bytes();
        b.push(relay.len().min(255) as u8);
        b.extend_from_slice(&relay[..relay.len().min(255)]);
        let ips: Vec<&SocketAddr> = self.addr.ip_addrs().take(12).collect();
        b.push(ips.len() as u8);
        for a in ips {
            match a.ip() {
                IpAddr::V4(v4) => {
                    b.push(4);
                    b.extend_from_slice(&v4.octets());
                }
                IpAddr::V6(v6) => {
                    b.push(6);
                    b.extend_from_slice(&v6.octets());
                }
            }
            b.extend_from_slice(&a.port().to_be_bytes());
        }
        let nick = self.nick.as_bytes();
        let n = nick.len().min(64);
        b.push(n as u8);
        b.extend_from_slice(&nick[..n]);
    }

    pub fn decode(s: &str) -> Result<Self> {
        let s: String = s.chars().filter(|c| !c.is_whitespace() && *c != '-').collect();
        let s = s.to_ascii_uppercase();
        if s.starts_with(GUILD_PREFIX) {
            bail!("isso é um convite de guilda: use \"Entrar numa guilda\" (o + na barra da esquerda)");
        }
        let Some(body) = s.strip_prefix(PREFIX) else {
            bail!("o código precisa começar com {PREFIX}");
        };
        let b = base32_decode(body)?;
        ensure!(b.len() > 3, "código curto demais");
        let (data, crc) = b.split_at(b.len() - 2);
        ensure!(
            crc16(data).to_be_bytes() == crc,
            "código corrompido (confira se copiou inteiro)"
        );
        let mut r = Reader { b: data, i: 0 };
        let ver = r.u8()?;
        ensure!(ver == 1 || ver == 2, "código de uma versão mais nova do Carillon: atualize o app");
        Self::read(&mut r, ver)
    }

    fn read(r: &mut Reader, ver: u8) -> Result<Self> {
        let id = EndpointId::from_bytes(r.take(32)?.try_into()?)?;
        let user = if ver >= 2 {
            let u: [u8; 32] = r.take(32)?.try_into()?;
            if u == [0u8; 32] { None } else { Some(PublicKey::from_bytes(&u)?) }
        } else {
            None
        };
        let mut addr = EndpointAddr::new(id);
        let rl = r.u8()? as usize;
        if rl > 0 {
            let url: RelayUrl = std::str::from_utf8(r.take(rl)?)?.parse()?;
            addr = addr.with_relay_url(url);
        }
        let n = r.u8()?;
        for _ in 0..n {
            let ip = match r.u8()? {
                4 => IpAddr::V4(Ipv4Addr::from(<[u8; 4]>::try_from(r.take(4)?)?)),
                6 => IpAddr::V6(Ipv6Addr::from(<[u8; 16]>::try_from(r.take(16)?)?)),
                k => bail!("tipo de endereço {k} inválido"),
            };
            let port = u16::from_be_bytes(r.take(2)?.try_into()?);
            addr = addr.with_addrs([TransportAddr::Ip(SocketAddr::new(ip, port))]);
        }
        let nl = r.u8()? as usize;
        let nick = String::from_utf8_lossy(r.take(nl)?).into_owned();
        Ok(Invite { addr, user, nick })
    }
}

const GUILD_PREFIX: &str = "SRV";

/// Convite de guilda: `SRV` + base32(versão, servidor, convite, nome,
/// aparelho de quem convidou com endereços, outros membros só pelo ID).
#[derive(Debug, Clone)]
pub struct GuildInvite {
    pub guild: crate::guild::GuildId,
    pub invite: crate::guild::InviteId,
    pub name: String,
    pub peer: Invite,
    /// Outros aparelhos que podem atender (achados pelo ID, via relay/DNS).
    pub extra: Vec<EndpointId>,
}

impl GuildInvite {
    pub fn encode(&self) -> String {
        let mut b = vec![1u8];
        b.extend_from_slice(&self.guild);
        b.extend_from_slice(&self.invite);
        let name = self.name.as_bytes();
        let n = name.len().min(64);
        b.push(n as u8);
        b.extend_from_slice(&name[..n]);
        self.peer.write(&mut b);
        let extra: Vec<&EndpointId> = self.extra.iter().take(3).collect();
        b.push(extra.len() as u8);
        for e in extra {
            b.extend_from_slice(e.as_bytes());
        }
        let crc = crc16(&b);
        b.extend_from_slice(&crc.to_be_bytes());
        format!("{GUILD_PREFIX}{}", base32_encode(&b))
    }

    pub fn decode(s: &str) -> Result<Self> {
        let s: String = s.chars().filter(|c| !c.is_whitespace() && *c != '-').collect();
        let s = s.to_ascii_uppercase();
        let Some(body) = s.strip_prefix(GUILD_PREFIX) else {
            if s.starts_with(PREFIX) {
                bail!("isso é um código de amizade: use \"Adicionar amigo\"");
            }
            bail!("o convite precisa começar com {GUILD_PREFIX}");
        };
        let b = base32_decode(body)?;
        ensure!(b.len() > 3, "convite curto demais");
        let (data, crc) = b.split_at(b.len() - 2);
        ensure!(crc16(data).to_be_bytes() == crc, "convite corrompido (confira se copiou inteiro)");
        let mut r = Reader { b: data, i: 0 };
        ensure!(r.u8()? == 1, "convite de uma versão mais nova do Carillon: atualize o app");
        let guild: [u8; 32] = r.take(32)?.try_into()?;
        let invite: [u8; 16] = r.take(16)?.try_into()?;
        let nl = r.u8()? as usize;
        let name = String::from_utf8_lossy(r.take(nl)?).into_owned();
        let peer = Invite::read(&mut r, 2)?;
        let n = r.u8()?;
        let mut extra = Vec::new();
        for _ in 0..n {
            extra.push(EndpointId::from_bytes(r.take(32)?.try_into()?)?);
        }
        Ok(GuildInvite { guild, invite, name, peer, extra })
    }
}

struct Reader<'a> {
    b: &'a [u8],
    i: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        ensure!(self.i + n <= self.b.len(), "código truncado");
        let s = &self.b[self.i..self.i + n];
        self.i += n;
        Ok(s)
    }
    fn u8(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }
}

fn crc16(data: &[u8]) -> u16 {
    // CRC-16/CCITT-FALSE
    let mut crc: u16 = 0xFFFF;
    for &byte in data {
        crc ^= (byte as u16) << 8;
        for _ in 0..8 {
            crc = if crc & 0x8000 != 0 { (crc << 1) ^ 0x1021 } else { crc << 1 };
        }
    }
    crc
}

fn base32_encode(data: &[u8]) -> String {
    let mut out = String::new();
    let (mut buf, mut bits) = (0u32, 0u32);
    for &b in data {
        buf = (buf << 8) | b as u32;
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(ALPHABET[((buf >> bits) & 31) as usize] as char);
        }
    }
    if bits > 0 {
        out.push(ALPHABET[((buf << (5 - bits)) & 31) as usize] as char);
    }
    out
}

fn base32_decode(s: &str) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    let (mut buf, mut bits) = (0u32, 0u32);
    for c in s.chars() {
        let c = match c {
            'O' => '0',
            'I' | 'L' => '1',
            c => c,
        };
        let Some(v) = ALPHABET.iter().position(|&a| a as char == c) else {
            bail!("caractere inválido no código: {c}");
        };
        buf = (buf << 5) | v as u32;
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits) as u8);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip() {
        let key = iroh::SecretKey::generate();
        let user = iroh::SecretKey::generate().public();
        let addr = EndpointAddr::new(key.public())
            .with_relay_url("https://relay.example.org./".parse().unwrap())
            .with_ip_addr("192.168.0.10:51234".parse().unwrap())
            .with_ip_addr("[2804:14c::1]:51234".parse().unwrap());
        let inv = Invite { addr: addr.clone(), user: Some(user), nick: "Luís".into() };
        let code = inv.encode();
        assert!(code.starts_with("CAR"));
        let back = Invite::decode(&code.to_lowercase()).unwrap();
        assert_eq!(back.addr, addr);
        assert_eq!(back.user, Some(user));
        assert_eq!(back.nick, "Luís");
        // troca um caractere do meio (o último pode cair só nos bits de enchimento)
        let mut bad: Vec<char> = code.chars().collect();
        let i = bad.len() / 2;
        bad[i] = if bad[i] == '0' { '1' } else { '0' };
        assert!(Invite::decode(&bad.into_iter().collect::<String>()).is_err());
    }

    #[test]
    fn relay_da_n0_fica_fora() {
        let key = iroh::SecretKey::generate();
        let addr = EndpointAddr::new(key.public())
            .with_relay_url("https://use1-1.relay.n0.iroh.link./".parse().unwrap())
            .with_ip_addr("[2804:14c::1]:51234".parse().unwrap());
        let code = Invite { addr, user: None, nick: "x".into() }.encode();
        let back = Invite::decode(&code).unwrap();
        assert_eq!(back.addr.relay_urls().count(), 0);
        assert!(code.len() < 150, "código com {} caracteres", code.len());
    }
}
