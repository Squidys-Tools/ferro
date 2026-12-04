//! Multiplayer servers saved by Minecraft in `<instance>/minecraft/servers.dat`, plus the Server List Ping
//! status protocol used to show whether they are online.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use base64::Engine;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};

use crate::icons;
use crate::instance::Instance;
use crate::nbt::{self, Compound, Document, Tag};

const SERVERS_DAT: &str = "servers.dat";
const DEFAULT_PORT: u16 = 25565;
const MAX_STATUS_PACKET: i32 = 2 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerAddress {
    pub host: String,
    pub port: u16,
}

impl ServerAddress {
    /// Minecraft's server address syntax: `host`, `host:port`, or a bracketed IPv6 literal. No port means 25565.
    pub fn parse(text: &str) -> Result<Self> {
        let text = text.trim();
        if text.is_empty() {
            bail!("server address is empty");
        }
        if text.chars().any(char::is_whitespace) {
            bail!("server address can't contain whitespace");
        }
        let (host, port) = if let Some(rest) = text.strip_prefix('[') {
            let end = rest.find(']').context("IPv6 address is missing its closing bracket")?;
            let host = &rest[..end];
            let tail = &rest[end + 1..];
            let port = match tail.strip_prefix(':') {
                Some(p) => p.parse::<u16>().context("bad server port")?,
                None if tail.is_empty() => DEFAULT_PORT,
                None => bail!("unexpected text after the IPv6 address"),
            };
            (host.to_string(), port)
        } else if text.matches(':').count() == 1 {
            let (host, port) = text.rsplit_once(':').expect("one colon");
            (host.to_string(), port.parse::<u16>().context("bad server port")?)
        } else {
            (text.to_string(), DEFAULT_PORT)
        };
        if host.is_empty() {
            bail!("server host is empty");
        }
        if port == 0 {
            bail!("server port can't be zero");
        }
        Ok(Self { host, port })
    }

    pub fn host_port(&self) -> String {
        if self.host.contains(':') { format!("[{}]:{}", self.host, self.port) } else { format!("{}:{}", self.host, self.port) }
    }
}

/// One entry in `servers.dat`. `icon` is the original base64 PNG so edits can preserve it.
#[derive(Debug, Clone)]
pub struct Server {
    pub name: String,
    pub address: String,
    pub icon: Option<String>,
    pub accept_textures: Option<bool>,
    pub hidden: bool,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct ServerStatus {
    pub online: bool,
    pub motd: String,
    pub players_online: u32,
    pub players_max: u32,
    pub version: String,
    pub latency_ms: u32,
}

fn path(instance: &Instance) -> PathBuf {
    instance.game_dir().join(SERVERS_DAT)
}

fn read_document(instance: &Instance) -> Result<Document> {
    match std::fs::read(path(instance)) {
        Ok(bytes) => Document::parse(&bytes).with_context(|| format!("parsing {}", path(instance).display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Document { name: vec![], root: vec![] }),
        Err(e) => Err(e).with_context(|| format!("reading {}", path(instance).display())),
    }
}

fn write_document(instance: &Instance, document: &Document) -> Result<()> {
    let path = path(instance);
    std::fs::create_dir_all(path.parent().expect("servers.dat has a parent"))?;
    let tmp = path.with_extension("dat.tmp");
    std::fs::write(&tmp, document.write()?)?;
    std::fs::rename(&tmp, &path).with_context(|| format!("replacing {}", path.display()))?;
    Ok(())
}

fn server_from(compound: &Compound) -> Server {
    let string = |key| nbt::get(compound, key).and_then(Tag::as_string).unwrap_or_default();
    Server {
        name: string("name"),
        address: string("ip"),
        icon: nbt::get(compound, "icon").and_then(Tag::as_string).filter(|s| !s.is_empty()),
        accept_textures: nbt::get(compound, "acceptTextures").and_then(Tag::as_bool),
        hidden: nbt::get(compound, "hidden").and_then(Tag::as_bool).unwrap_or(false),
    }
}

fn server_compounds(document: &Document) -> Result<Vec<&Compound>> {
    let Some(tag) = nbt::get(&document.root, "servers") else { return Ok(vec![]) };
    let Tag::List { element, items } = tag else { bail!("servers.dat `servers` tag isn't a list") };
    if items.is_empty() {
        return Ok(vec![]);
    }
    if *element != nbt::tag::COMPOUND {
        bail!("servers.dat `servers` list isn't a list of compounds");
    }
    items
        .iter()
        .map(|tag| match tag {
            Tag::Compound(c) => Ok(c),
            _ => bail!("servers.dat has a non-compound server entry"),
        })
        .collect()
}

pub fn list(instance: &Instance) -> Result<Vec<Server>> {
    let document = read_document(instance)?;
    Ok(server_compounds(&document)?.into_iter().map(server_from).collect())
}

fn servers_list_mut(root: &mut Compound) -> Result<&mut Vec<Tag>> {
    let pos = match root.iter().position(|(name, _)| name == b"servers") {
        Some(pos) => pos,
        None => {
            root.push((b"servers".to_vec(), Tag::List { element: nbt::tag::COMPOUND, items: vec![] }));
            root.len() - 1
        }
    };
    let tag = &mut root[pos].1;
    if !matches!(tag, Tag::List { .. }) {
        *tag = Tag::List { element: nbt::tag::COMPOUND, items: vec![] };
    }
    let Tag::List { element, items } = tag else { unreachable!("replaced non-list") };
    if *element != nbt::tag::COMPOUND {
        if items.is_empty() {
            *element = nbt::tag::COMPOUND;
        } else {
            bail!("servers.dat `servers` list isn't a list of compounds");
        }
    }
    Ok(items)
}

fn validate(name: &str, address: &str) -> Result<(String, ServerAddress)> {
    let name = name.trim();
    if name.is_empty() {
        bail!("server name is empty");
    }
    let address = ServerAddress::parse(address)?;
    Ok((name.to_string(), address))
}

fn new_compound(name: &str, address: &str) -> Compound {
    let mut compound = Vec::new();
    nbt::set_string(&mut compound, "name", name);
    nbt::set_string(&mut compound, "ip", address);
    compound
}

pub fn add(instance: &Instance, name: &str, address: &str) -> Result<()> {
    let (name, _) = validate(name, address)?;
    let mut document = read_document(instance)?;
    servers_list_mut(&mut document.root)?.push(Tag::Compound(new_compound(&name, address.trim())));
    write_document(instance, &document)
}

pub fn update(instance: &Instance, index: usize, name: &str, address: &str) -> Result<()> {
    let (name, _) = validate(name, address)?;
    let mut document = read_document(instance)?;
    let servers = servers_list_mut(&mut document.root)?;
    let Some(Tag::Compound(compound)) = servers.get_mut(index) else { bail!("no server {index} in servers.dat") };
    nbt::set_string(compound, "name", &name);
    nbt::set_string(compound, "ip", address.trim());
    write_document(instance, &document)
}

pub fn remove(instance: &Instance, index: usize) -> Result<()> {
    let mut document = read_document(instance)?;
    let servers = servers_list_mut(&mut document.root)?;
    if index >= servers.len() {
        bail!("no server {index} in servers.dat");
    }
    servers.remove(index);
    write_document(instance, &document)
}

/// Rewrites the whole list. Used by the demo generator; interactive edits use the preserving operations above.
pub(crate) fn write_entries(instance: &Instance, entries: &[Server]) -> Result<()> {
    let compounds = entries
        .iter()
        .map(|server| {
            let mut compound = new_compound(&server.name, &server.address);
            if let Some(icon) = &server.icon {
                nbt::set_string(&mut compound, "icon", icon);
            }
            if let Some(accept) = server.accept_textures {
                compound.push((b"acceptTextures".to_vec(), Tag::Byte(if accept { 1 } else { 0 })));
            }
            if server.hidden {
                compound.push((b"hidden".to_vec(), Tag::Byte(1)));
            }
            Tag::Compound(compound)
        })
        .collect();
    let document = Document { name: vec![], root: vec![(b"servers".to_vec(), Tag::List { element: nbt::tag::COMPOUND, items: compounds })] };
    write_document(instance, &document)
}

/// The server icon decoded like a project icon: `size` x `size` RGBA.
pub fn icon(instance: &Instance, index: usize, size: u32) -> Result<icons::Icon> {
    let servers = list(instance)?;
    let server = servers.get(index).with_context(|| format!("no server {index} in servers.dat"))?;
    let encoded = server.icon.as_deref().context("server has no icon")?;
    let encoded = encoded.trim().strip_prefix("data:image/png;base64,").unwrap_or(encoded.trim());
    let png = base64::engine::general_purpose::STANDARD.decode(encoded).context("server icon isn't valid base64")?;
    icons::decode(&png, size)
}

// ---------------------------------------------------------------------------------------------------------------
// Server List Ping

fn varint(out: &mut Vec<u8>, mut value: i32) {
    loop {
        let mut byte = (value & 0x7F) as u8;
        value = ((value as u32) >> 7) as i32;
        if value != 0 {
            byte |= 0x80;
        }
        out.push(byte);
        if value == 0 {
            break;
        }
    }
}

fn packet(out: &mut Vec<u8>, id: i32, payload: &[u8]) {
    let mut body = Vec::new();
    varint(&mut body, id);
    body.extend_from_slice(payload);
    varint(out, body.len() as i32);
    out.extend_from_slice(&body);
}

fn mc_string(out: &mut Vec<u8>, text: &str) {
    varint(out, text.len() as i32);
    out.extend_from_slice(text.as_bytes());
}

fn handshake_packet(host: &str, port: u16) -> Vec<u8> {
    let mut payload = Vec::new();
    varint(&mut payload, 767); // a modern protocol version; servers don't use it for status
    mc_string(&mut payload, host);
    payload.extend_from_slice(&port.to_be_bytes());
    varint(&mut payload, 1); // next state: status
    let mut out = Vec::new();
    packet(&mut out, 0, &payload);
    packet(&mut out, 0, &[]); // status request
    out
}

async fn read_varint<S: AsyncRead + Unpin>(stream: &mut S) -> Result<i32> {
    let mut value = 0u32;
    for shift in (0..35).step_by(7) {
        let byte = stream.read_u8().await?;
        value |= u32::from(byte & 0x7F) << shift;
        if byte & 0x80 == 0 {
            return Ok(value as i32);
        }
    }
    bail!("varint is longer than five bytes");
}

fn varint_slice(bytes: &[u8], pos: &mut usize) -> Result<i32> {
    let mut value = 0u32;
    for shift in (0..35).step_by(7) {
        let Some(&byte) = bytes.get(*pos) else { bail!("truncated varint") };
        *pos += 1;
        value |= u32::from(byte & 0x7F) << shift;
        if byte & 0x80 == 0 {
            return Ok(value as i32);
        }
    }
    bail!("varint is longer than five bytes");
}

async fn read_packet<S: AsyncRead + Unpin>(stream: &mut S) -> Result<(i32, Vec<u8>)> {
    let len = read_varint(stream).await?;
    if len <= 0 || len > MAX_STATUS_PACKET {
        bail!("bad status packet length {len}");
    }
    let mut bytes = vec![0; len as usize];
    stream.read_exact(&mut bytes).await?;
    let mut pos = 0;
    let id = varint_slice(&bytes, &mut pos)?;
    Ok((id, bytes.split_off(pos)))
}

async fn ping_inner(address: &ServerAddress) -> Result<Vec<u8>> {
    let host = address.host.as_str();
    let mut stream = tokio::net::TcpStream::connect((host, address.port)).await.with_context(|| format!("connecting to {}", address.host_port()))?;
    stream.write_all(&handshake_packet(host, address.port)).await?;
    let (id, payload) = read_packet(&mut stream).await?;
    if id != 0 {
        bail!("server answered with packet {id}, not a status response");
    }
    let mut pos = 0;
    let len = varint_slice(&payload, &mut pos)?;
    if len < 0 || pos + len as usize > payload.len() {
        bail!("truncated status response");
    }
    Ok(payload[pos..pos + len as usize].to_vec())
}

/// Pings `address` (host or host:port) and parses the JSON status. `timeout` covers DNS, TCP and the response.
pub async fn ping(address_text: &str, timeout: Duration) -> Result<ServerStatus> {
    let address = ServerAddress::parse(address_text)?;
    let started = Instant::now();
    let json = tokio::time::timeout(timeout, ping_inner(&address))
        .await
        .map_err(|_| anyhow!("pinging {} timed out", address.host_port()))??;
    let mut status = parse_status_response(&json)?;
    status.online = true;
    status.latency_ms = started.elapsed().as_millis() as u32;
    Ok(status)
}

fn text_of(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Array(items) => items.iter().map(text_of).collect(),
        serde_json::Value::Object(map) => {
            let mut out = map.get("text").and_then(serde_json::Value::as_str).unwrap_or_default().to_string();
            if let Some(extra) = map.get("extra") {
                out.push_str(&text_of(extra));
            }
            out
        }
        _ => String::new(),
    }
}

fn formatting_code(c: char) -> bool {
    matches!(c.to_ascii_lowercase(), '0'..='9' | 'a'..='f' | 'k'..='o' | 'r')
}

/// Removes section-sign formatting codes (and legacy ampersand codes when they are really codes).
pub fn strip_formatting(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '§' || ch == '&' && chars.peek().is_some_and(|next| formatting_code(*next)) {
            chars.next();
        } else {
            out.push(ch);
        }
    }
    out
}

pub fn parse_status_response(json: &[u8]) -> Result<ServerStatus> {
    #[derive(Deserialize)]
    struct Wire {
        version: Option<Version>,
        players: Option<Players>,
        description: Option<serde_json::Value>,
    }
    #[derive(Deserialize)]
    struct Version {
        name: Option<String>,
    }
    #[derive(Deserialize)]
    struct Players {
        online: Option<u32>,
        max: Option<u32>,
    }
    let wire: Wire = serde_json::from_slice(json).context("status response isn't valid JSON")?;
    let motd = wire.description.as_ref().map(text_of).unwrap_or_default();
    Ok(ServerStatus {
        online: false,
        motd: strip_formatting(&motd),
        players_online: wire.players.as_ref().and_then(|p| p.online).unwrap_or(0),
        players_max: wire.players.as_ref().and_then(|p| p.max).unwrap_or(0),
        version: wire.version.and_then(|v| v.name).unwrap_or_default(),
        latency_ms: 0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::instance::{InstanceConfig, JavaSettings, Loader};

    fn instance() -> Instance {
        let dir = std::env::temp_dir().join(format!("ferro-servers-{}", uuid::Uuid::new_v4().simple()));
        let config = InstanceConfig { name: "t".into(), minecraft: "1".into(), loader: Loader::Vanilla, java: JavaSettings::default(), window: None, modpack: None, group: None, created: 0 };
        Instance { id: "t".into(), dir, config }
    }

    #[test]
    fn parses_server_addresses() {
        assert_eq!(ServerAddress::parse("example.com").unwrap(), ServerAddress { host: "example.com".into(), port: 25565 });
        assert_eq!(ServerAddress::parse("example.com:25566").unwrap(), ServerAddress { host: "example.com".into(), port: 25566 });
        assert_eq!(ServerAddress::parse("[2001:db8::1]:25566").unwrap().host_port(), "[2001:db8::1]:25566");
        assert_eq!(ServerAddress::parse("2001:db8::1").unwrap().host_port(), "[2001:db8::1]:25565");
        assert!(ServerAddress::parse("example.com:0").is_err());
        assert!(ServerAddress::parse("bad host").is_err());
    }

    #[test]
    fn edits_preserve_unknown_tags_and_order() {
        let inst = instance();
        std::fs::create_dir_all(inst.game_dir()).unwrap();
        let unknown = Tag::Compound(vec![(b"nested".to_vec(), Tag::Int(42))]);
        let server = Tag::Compound(vec![
            (b"unknown".to_vec(), unknown.clone()),
            (b"name".to_vec(), Tag::String(nbt::mutf8_encode("Old"))),
            (b"ip".to_vec(), Tag::String(nbt::mutf8_encode("old.example.com"))),
        ]);
        let document = Document {
            name: vec![],
            root: vec![
                (b"rootUnknown".to_vec(), Tag::Byte(7)),
                (b"servers".to_vec(), Tag::List { element: nbt::tag::COMPOUND, items: vec![server] }),
            ],
        };
        std::fs::write(inst.game_dir().join(SERVERS_DAT), document.write().unwrap()).unwrap();

        update(&inst, 0, "New Name", "new.example.com:25570").unwrap();
        add(&inst, "Second", "second.example.com").unwrap();
        let bytes = std::fs::read(inst.game_dir().join(SERVERS_DAT)).unwrap();
        let after = Document::parse(&bytes).unwrap();
        assert_eq!(after.root[0].0, b"rootUnknown");
        let Tag::List { items, .. } = &after.root[1].1 else { panic!("servers list") };
        let Tag::Compound(first) = &items[0] else { panic!("server compound") };
        assert_eq!(first[0].0, b"unknown");
        assert_eq!(first[0].1, unknown);
        assert_eq!(first[1].0, b"name");
        assert_eq!(server_from(first).name, "New Name");
        assert_eq!(server_from(first).address, "new.example.com:25570");
        assert_eq!(items.len(), 2);
        remove(&inst, 0).unwrap();
        let remaining = list(&inst).unwrap();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].name, "Second");
        std::fs::remove_dir_all(&inst.dir).unwrap();
    }

    #[test]
    fn parses_status_json_and_strips_formatting() {
        let json = r#"{
            "version":{"name":"1.21.1","protocol":767},
            "players":{"online":17,"max":100},
            "description":{"text":"§aGreen §lBold","extra":[{"text":" &cRed & plain"}]}
        }"#.as_bytes();
        let status = parse_status_response(json).unwrap();
        assert_eq!(status.version, "1.21.1");
        assert_eq!((status.players_online, status.players_max), (17, 100));
        assert_eq!(status.motd, "Green Bold Red & plain");
    }

    #[test]
    fn parses_plain_string_motd() {
        let status = parse_status_response(r#"{"description":"§6Hello §fthere"}"#.as_bytes()).unwrap();
        assert_eq!(status.motd, "Hello there");
    }

    #[test]
    fn handshake_is_a_valid_status_request() {
        let bytes = handshake_packet("example.com", 25565);
        let mut pos = 0;
        let len = varint_slice(&bytes, &mut pos).unwrap() as usize;
        assert!(len > 0);
        assert_eq!(varint_slice(&bytes, &mut pos).unwrap(), 0);
    }
}
