//! Driverless eSCL (Apple AirScan / Mopria) flatbed scanner backend.
//!
//! Works across Windows, macOS, and Linux with zero vendor driver installation for any
//! modern network or IPP-USB flatbed scanner exposing `/eSCL/ScannerCapabilities` and
//! `/eSCL/ScanJobs` over HTTP/1.1.

use std::collections::{BTreeSet, HashMap};
use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream, ToSocketAddrs, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::error::ScanError;
use crate::image_buf::{BitDepth, ScanImage, MM_PER_INCH};
use crate::scanner::{
    BackendKind, FlatbedScanner, ScanRectMm, ScanRequest, ScannerCapabilities, ScannerDescriptor,
};

const ESCL_UNITS_PER_INCH: f64 = 300.0;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
const CAP_READ_TIMEOUT: Duration = Duration::from_secs(3);
const SCAN_POLL_SLICE: Duration = Duration::from_millis(250);
const SCAN_MAX_WAIT: Duration = Duration::from_secs(180);

/// Parsed eSCL HTTP endpoint (`http://host:port/root`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EsclEndpoint {
    pub host: String,
    pub port: u16,
    /// Root path without trailing slash, e.g. `"/eSCL"`.
    pub root_path: String,
}

impl EsclEndpoint {
    /// Parse a user-supplied or discovered eSCL URL.
    ///
    /// Accepts forms like:
    /// - `http://192.168.1.50/eSCL`
    /// - `http://192.168.1.50:8080/eSCL/`
    /// - `192.168.1.50` (defaults to port 80 and `/eSCL`)
    pub fn parse(raw: &str) -> Result<Self, ScanError> {
        let trimmed = raw.trim().trim_start_matches("escl:");
        if trimmed.is_empty() {
            return Err(ScanError::NoScanner("empty eSCL URL".into()));
        }
        if trimmed.to_ascii_lowercase().starts_with("https://") {
            return Err(ScanError::Protocol(
                "HTTPS eSCL endpoints are not yet supported; use the scanner's HTTP eSCL port (usually port 80 or 8080)"
                    .into(),
            ));
        }
        let rest = trimmed
            .strip_prefix("http://")
            .or_else(|| trimmed.strip_prefix("HTTP://"))
            .unwrap_or(trimmed);

        let (authority, path_part) = match rest.find('/') {
            Some(idx) => (&rest[..idx], &rest[idx..]),
            None => (rest, ""),
        };
        if authority.is_empty() {
            return Err(ScanError::NoScanner(format!("invalid eSCL URL: {raw}")));
        }

        let (host, port) = if let Some(bracket_end) = authority.rfind(']') {
            let h = authority[..=bracket_end].to_string();
            let p = authority[bracket_end + 1..]
                .strip_prefix(':')
                .and_then(|s| s.parse::<u16>().ok())
                .unwrap_or(80);
            (h, p)
        } else if let Some((h, p_str)) = authority.rsplit_once(':') {
            let p = p_str
                .parse::<u16>()
                .map_err(|_| ScanError::NoScanner(format!("invalid port in eSCL URL: {raw}")))?;
            (h.to_string(), p)
        } else {
            (authority.to_string(), 80)
        };

        let cleaned_path = path_part.trim_end_matches('/');
        let root_path = if cleaned_path.is_empty() {
            "/eSCL".to_string()
        } else if cleaned_path.starts_with('/') {
            cleaned_path.to_string()
        } else {
            format!("/{cleaned_path}")
        };

        Ok(Self {
            host,
            port,
            root_path,
        })
    }

    pub fn base_url(&self) -> String {
        if self.port == 80 {
            format!("http://{}{}", self.host, self.root_path)
        } else {
            format!("http://{}:{}{}", self.host, self.port, self.root_path)
        }
    }

    fn host_header(&self) -> String {
        if self.port == 80 {
            self.host.clone()
        } else {
            format!("{}:{}", self.host, self.port)
        }
    }

    fn path_for(&self, suffix: &str) -> String {
        let sfx = suffix.trim_start_matches('/');
        format!("{}/{sfx}", self.root_path.trim_end_matches('/'))
    }
}

#[derive(Debug, Clone)]
struct HttpResponse {
    status: u16,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

fn connect_with_timeout(host: &str, port: u16, timeout: Duration) -> Result<TcpStream, ScanError> {
    let addrs: Vec<SocketAddr> = (host, port)
        .to_socket_addrs()
        .map_err(|e| ScanError::NoScanner(format!("cannot resolve {host}:{port}: {e}")))?
        .collect();
    if addrs.is_empty() {
        return Err(ScanError::NoScanner(format!(
            "no addresses resolved for {host}:{port}"
        )));
    }
    let mut last_err = None;
    for addr in addrs {
        match TcpStream::connect_timeout(&addr, timeout) {
            Ok(s) => return Ok(s),
            Err(e) => last_err = Some(e),
        }
    }
    Err(ScanError::NoScanner(format!(
        "failed to connect to {host}:{port}: {}",
        last_err
            .map(|e| e.to_string())
            .unwrap_or_else(|| "unknown error".into())
    )))
}

fn http_request(
    host: &str,
    port: u16,
    host_header: &str,
    method: &str,
    path: &str,
    content_type: Option<&str>,
    body: &[u8],
    timeout: Duration,
    cancel: Option<&AtomicBool>,
) -> Result<HttpResponse, ScanError> {
    if let Some(c) = cancel {
        if c.load(Ordering::Acquire) {
            return Err(ScanError::Cancelled);
        }
    }

    let mut stream = connect_with_timeout(host, port, CONNECT_TIMEOUT)?;
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
    let slice_timeout = if cancel.is_some() {
        SCAN_POLL_SLICE
    } else {
        timeout
    };
    let _ = stream.set_read_timeout(Some(slice_timeout));

    let mut req = Vec::with_capacity(256 + body.len());
    req.extend_from_slice(
        format!(
            "{method} {path} HTTP/1.1\r\nHost: {host_header}\r\nUser-Agent: InstantScan/0.2\r\nConnection: close\r\n"
        )
        .as_bytes(),
    );
    if let Some(ct) = content_type {
        req.extend_from_slice(format!("Content-Type: {ct}\r\n").as_bytes());
    }
    if !body.is_empty() || method == "POST" {
        req.extend_from_slice(format!("Content-Length: {}\r\n", body.len()).as_bytes());
    }
    req.extend_from_slice(b"\r\n");
    req.extend_from_slice(body);

    stream
        .write_all(&req)
        .map_err(|e| ScanError::Protocol(format!("eSCL write failed: {e}")))?;
    let _ = stream.flush();

    let deadline = Instant::now() + timeout;
    let mut raw = Vec::with_capacity(16 * 1024);
    let mut buf = [0u8; 16 * 1024];
    loop {
        if let Some(c) = cancel {
            if c.load(Ordering::Acquire) {
                return Err(ScanError::Cancelled);
            }
        }
        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => raw.extend_from_slice(&buf[..n]),
            Err(ref e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::TimedOut =>
            {
                if Instant::now() >= deadline {
                    return Err(ScanError::Protocol(format!(
                        "eSCL {method} {path} timed out after {}s",
                        timeout.as_secs()
                    )));
                }
                continue;
            }
            Err(ref e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => {
                return Err(ScanError::Protocol(format!(
                    "eSCL read failed on {method} {path}: {e}"
                )));
            }
        }
    }

    parse_http_response(&raw)
}

fn parse_http_response(raw: &[u8]) -> Result<HttpResponse, ScanError> {
    let header_end = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| ScanError::Protocol("malformed HTTP response from eSCL scanner".into()))?;
    let head_str = String::from_utf8_lossy(&raw[..header_end]);
    let mut lines = head_str.split("\r\n");
    let status_line = lines
        .next()
        .ok_or_else(|| ScanError::Protocol("empty HTTP status line".into()))?;
    let status = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .ok_or_else(|| ScanError::Protocol(format!("invalid HTTP status line: {status_line}")))?;

    let mut headers = HashMap::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }

    let raw_body = &raw[header_end + 4..];
    let is_chunked = headers
        .get("transfer-encoding")
        .map(|v| v.to_ascii_lowercase().contains("chunked"))
        .unwrap_or(false);
    let body = if is_chunked {
        decode_chunked_body(raw_body)?
    } else if let Some(cl) = headers
        .get("content-length")
        .and_then(|v| v.parse::<usize>().ok())
    {
        raw_body[..raw_body.len().min(cl)].to_vec()
    } else {
        raw_body.to_vec()
    };

    Ok(HttpResponse {
        status,
        headers,
        body,
    })
}

fn decode_chunked_body(mut data: &[u8]) -> Result<Vec<u8>, ScanError> {
    let mut out = Vec::with_capacity(data.len());
    loop {
        let Some(crlf) = data.windows(2).position(|w| w == b"\r\n") else {
            break;
        };
        let size_str = std::str::from_utf8(&data[..crlf])
            .unwrap_or("")
            .split(';')
            .next()
            .unwrap_or("")
            .trim();
        let chunk_len = usize::from_str_radix(size_str, 16).map_err(|_| {
            ScanError::Protocol(format!("invalid HTTP chunk size '{size_str}'"))
        })?;
        data = &data[crlf + 2..];
        if chunk_len == 0 {
            break;
        }
        if data.len() < chunk_len {
            out.extend_from_slice(data);
            break;
        }
        out.extend_from_slice(&data[..chunk_len]);
        data = &data[chunk_len..];
        if data.starts_with(b"\r\n") {
            data = &data[2..];
        }
    }
    Ok(out)
}

/// Find the text inside the first XML element whose local tag name matches `local_name`
/// (ignoring any namespace prefix like `scan:` or `pwg:`).
fn xml_find_first<'a>(xml: &'a str, local_name: &str) -> Option<&'a str> {
    xml_find_all(xml, local_name).into_iter().next()
}

/// Find the inner text of every XML element whose local tag name matches `local_name`.
fn xml_find_all<'a>(xml: &'a str, local_name: &str) -> Vec<&'a str> {
    let mut results = Vec::new();
    let bytes = xml.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let Some(lt_rel) = xml[i..].find('<') else {
            break;
        };
        let lt = i + lt_rel;
        if lt + 1 >= bytes.len() {
            break;
        }
        let next = bytes[lt + 1];
        if next == b'/' || next == b'?' || next == b'!' {
            i = lt + 1;
            continue;
        }
        let Some(gt_rel) = xml[lt + 1..].find('>') else {
            break;
        };
        let gt = lt + 1 + gt_rel;
        let open_inner = &xml[lt + 1..gt];
        if open_inner.ends_with('/') {
            i = gt + 1;
            continue;
        }
        let full_tag = open_inner
            .split(|c: char| c.is_ascii_whitespace())
            .next()
            .unwrap_or("");
        let tag_local = full_tag.rsplit(':').next().unwrap_or(full_tag);
        if tag_local.eq_ignore_ascii_case(local_name) {
            let content_start = gt + 1;
            let close_needle = format!("</{full_tag}>");
            if let Some(close_rel) = xml[content_start..].find(&close_needle) {
                let content_end = content_start + close_rel;
                results.push(xml[content_start..content_end].trim());
                i = content_end + close_needle.len();
                continue;
            }
        }
        i = gt + 1;
    }
    results
}

#[derive(Debug, Clone)]
struct ParsedEsclCaps {
    make_and_model: String,
    manufacturer: String,
    max_width_300: u32,
    max_height_300: u32,
    supported_dpis: Vec<u32>,
    supports_png: bool,
    supports_jpeg: bool,
    supports_rgb48: bool,
}

fn parse_escl_capabilities(xml: &str) -> Result<ParsedEsclCaps, ScanError> {
    let make_and_model = xml_find_first(xml, "MakeAndModel")
        .filter(|s| !s.is_empty())
        .unwrap_or("eSCL Flatbed Scanner")
        .to_string();
    let manufacturer = xml_find_first(xml, "Manufacturer")
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .unwrap_or_else(|| {
            make_and_model
                .split_whitespace()
                .next()
                .unwrap_or("AirScan")
                .to_string()
        });

    let platen = xml_find_first(xml, "PlatenInputCaps")
        .or_else(|| xml_find_first(xml, "Platen"))
        .unwrap_or(xml);

    let max_width_300 = xml_find_first(platen, "MaxWidth")
        .and_then(|s| s.parse::<u32>().ok())
        .filter(|&v| v >= 300)
        .unwrap_or(2550);
    let max_height_300 = xml_find_first(platen, "MaxHeight")
        .and_then(|s| s.parse::<u32>().ok())
        .filter(|&v| v >= 300)
        .unwrap_or(3508);

    let mut dpis: Vec<u32> = xml_find_all(platen, "XResolution")
        .into_iter()
        .filter_map(|s| s.parse::<u32>().ok())
        .filter(|&d| d >= 50 && d <= 4800)
        .collect();
    dpis.sort_unstable();
    dpis.dedup();
    if dpis.is_empty() {
        dpis = vec![75, 100, 150, 200, 300, 600];
    }

    let formats = xml_find_all(platen, "DocumentFormat");
    let supports_png = formats
        .iter()
        .any(|f| f.eq_ignore_ascii_case("image/png"));
    let supports_jpeg = formats
        .iter()
        .any(|f| f.eq_ignore_ascii_case("image/jpeg"));

    let color_modes = xml_find_all(platen, "ColorMode");
    let supports_rgb48 = color_modes
        .iter()
        .any(|m| m.eq_ignore_ascii_case("RGB48"));

    Ok(ParsedEsclCaps {
        make_and_model,
        manufacturer,
        max_width_300,
        max_height_300,
        supported_dpis: dpis,
        supports_png,
        supports_jpeg,
        supports_rgb48,
    })
}

fn fetch_escl_capabilities(endpoint: &EsclEndpoint) -> Result<ParsedEsclCaps, ScanError> {
    let resp = http_request(
        &endpoint.host,
        endpoint.port,
        &endpoint.host_header(),
        "GET",
        &endpoint.path_for("ScannerCapabilities"),
        None,
        &[],
        CAP_READ_TIMEOUT,
        None,
    )?;
    if resp.status < 200 || resp.status >= 300 {
        return Err(ScanError::NoScanner(format!(
            "eSCL ScannerCapabilities returned HTTP {}",
            resp.status
        )));
    }
    let xml = String::from_utf8_lossy(&resp.body);
    parse_escl_capabilities(&xml)
}

/// Quick UDP multicast DNS-SD query for `_uscan._tcp.local.` (HTTP eSCL / AirScan scanners).
/// Returns discovered `http://<ip>:<port>/<rs>` URLs within ~350 ms.
pub fn discover_mdns_escl_urls(wait: Duration) -> Vec<String> {
    let sock = match UdpSocket::bind("0.0.0.0:0") {
        Ok(s) => s,
        Err(_) => return Vec::new(),
    };
    let _ = sock.set_read_timeout(Some(Duration::from_millis(80)));
    let _ = sock.set_multicast_ttl_v4(255);

    let query = build_mdns_ptr_query("_uscan._tcp.local");
    let mdns_dest: SocketAddr = (Ipv4Addr::new(224, 0, 0, 251), 5353).into();
    if sock.send_to(&query, mdns_dest).is_err() {
        return Vec::new();
    }

    let mut srv_map: HashMap<String, (String, u16)> = HashMap::new();
    let mut txt_rs_map: HashMap<String, String> = HashMap::new();
    let mut a_map: HashMap<String, Ipv4Addr> = HashMap::new();

    let deadline = Instant::now() + wait;
    let mut pkt = [0u8; 4096];
    while Instant::now() < deadline {
        match sock.recv_from(&mut pkt) {
            Ok((n, _)) if n >= 12 => {
                parse_mdns_response(&pkt[..n], &mut srv_map, &mut txt_rs_map, &mut a_map);
            }
            _ => continue,
        }
    }

    let mut urls = BTreeSet::new();
    for (service_name, (target_host, port)) in srv_map {
        let host_key = target_host.to_ascii_lowercase();
        let host = a_map
            .get(&host_key)
            .map(|ip| ip.to_string())
            .unwrap_or(target_host);
        let rs = txt_rs_map
            .get(&service_name)
            .cloned()
            .unwrap_or_else(|| "eSCL".to_string());
        let root = format!("/{}", rs.trim_matches('/'));
        urls.insert(format!("http://{host}:{port}{root}"));
    }
    urls.into_iter().collect()
}

fn build_mdns_ptr_query(service: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(64);
    // Transaction ID=0, Flags=0, QDCOUNT=1, AN/NS/AR=0
    out.extend_from_slice(&[0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0]);
    for label in service.split('.') {
        let b = label.as_bytes();
        out.push(b.len() as u8);
        out.extend_from_slice(b);
    }
    out.push(0);
    // QTYPE = PTR (12), QCLASS = IN | QU (0x8001 requests unicast response to our ephemeral port)
    out.extend_from_slice(&12u16.to_be_bytes());
    out.extend_from_slice(&0x8001u16.to_be_bytes());
    out
}

fn read_dns_name(pkt: &[u8], mut off: usize) -> Option<(String, usize)> {
    let mut labels = Vec::new();
    let mut jumped = false;
    let mut end_off = off;
    let mut guard = 0usize;

    while off < pkt.len() && guard < 64 {
        guard += 1;
        let len = pkt[off];
        if len == 0 {
            if !jumped {
                end_off = off + 1;
            }
            return Some((labels.join("."), end_off));
        }
        if (len & 0xC0) == 0xC0 {
            if off + 1 >= pkt.len() {
                return None;
            }
            let ptr = (((len & 0x3F) as usize) << 8) | (pkt[off + 1] as usize);
            if !jumped {
                end_off = off + 2;
                jumped = true;
            }
            off = ptr;
        } else {
            let l = len as usize;
            if off + 1 + l > pkt.len() {
                return None;
            }
            labels.push(String::from_utf8_lossy(&pkt[off + 1..off + 1 + l]).to_string());
            off += 1 + l;
        }
    }
    None
}

fn parse_mdns_response(
    pkt: &[u8],
    srv_map: &mut HashMap<String, (String, u16)>,
    txt_rs_map: &mut HashMap<String, String>,
    a_map: &mut HashMap<String, Ipv4Addr>,
) {
    if pkt.len() < 12 {
        return;
    }
    let qdcount = u16::from_be_bytes([pkt[4], pkt[5]]) as usize;
    let ancount = u16::from_be_bytes([pkt[6], pkt[7]]) as usize;
    let nscount = u16::from_be_bytes([pkt[8], pkt[9]]) as usize;
    let arcount = u16::from_be_bytes([pkt[10], pkt[11]]) as usize;

    let mut off = 12usize;
    for _ in 0..qdcount {
        let Some((_, next)) = read_dns_name(pkt, off) else {
            return;
        };
        off = next + 4;
        if off > pkt.len() {
            return;
        }
    }

    for _ in 0..(ancount + nscount + arcount) {
        let Some((name, next)) = read_dns_name(pkt, off) else {
            return;
        };
        if next + 10 > pkt.len() {
            return;
        }
        let rtype = u16::from_be_bytes([pkt[next], pkt[next + 1]]);
        let rdlen = u16::from_be_bytes([pkt[next + 8], pkt[next + 9]]) as usize;
        let rdata_off = next + 10;
        if rdata_off + rdlen > pkt.len() {
            return;
        }
        let rdata = &pkt[rdata_off..rdata_off + rdlen];

        match rtype {
            // A record (IPv4)
            1 if rdlen == 4 => {
                a_map.insert(
                    name.to_ascii_lowercase(),
                    Ipv4Addr::new(rdata[0], rdata[1], rdata[2], rdata[3]),
                );
            }
            // TXT record
            16 => {
                let mut pos = 0usize;
                while pos < rdata.len() {
                    let slen = rdata[pos] as usize;
                    pos += 1;
                    if pos + slen > rdata.len() {
                        break;
                    }
                    let entry = String::from_utf8_lossy(&rdata[pos..pos + slen]);
                    if let Some(val) = entry.strip_prefix("rs=") {
                        if !val.trim().is_empty() {
                            txt_rs_map.insert(name.to_ascii_lowercase(), val.trim().to_string());
                        }
                    }
                    pos += slen;
                }
            }
            // SRV record
            33 if rdlen > 6 => {
                let port = u16::from_be_bytes([rdata[4], rdata[5]]);
                if let Some((target, _)) = read_dns_name(pkt, rdata_off + 6) {
                    if name.to_ascii_lowercase().contains("_uscan._tcp") {
                        srv_map.insert(name.to_ascii_lowercase(), (target, port));
                    }
                }
            }
            _ => {}
        }
        off = rdata_off + rdlen;
    }
}

/// Discover eSCL / AirScan scanners from configured URLs, `INSTANT_SCAN_ESCL_URLS`, and mDNS.
pub fn discover_escl_scanners(extra_urls: &[String]) -> Vec<ScannerDescriptor> {
    let mut candidate_urls: BTreeSet<String> = BTreeSet::new();
    for u in extra_urls {
        if let Ok(ep) = EsclEndpoint::parse(u) {
            candidate_urls.insert(ep.base_url());
        }
    }
    if let Ok(env_urls) = std::env::var("INSTANT_SCAN_ESCL_URLS") {
        for part in env_urls.split([',', ';']) {
            if let Ok(ep) = EsclEndpoint::parse(part) {
                candidate_urls.insert(ep.base_url());
            }
        }
    }
    let enable_mdns = std::env::var("INSTANT_SCAN_DISABLE_MDNS")
        .map(|v| v.trim() != "1")
        .unwrap_or(true);
    if enable_mdns {
        for u in discover_mdns_escl_urls(Duration::from_millis(320)) {
            if let Ok(ep) = EsclEndpoint::parse(&u) {
                candidate_urls.insert(ep.base_url());
            }
        }
    }

    let mut out = Vec::new();
    for url in candidate_urls {
        let Ok(ep) = EsclEndpoint::parse(&url) else {
            continue;
        };
        let id = format!("escl:{}", ep.base_url());
        match fetch_escl_capabilities(&ep) {
            Ok(caps) => {
                out.push(ScannerDescriptor {
                    id,
                    name: format!("{} (AirScan)", caps.make_and_model),
                    vendor: caps.manufacturer,
                    backend: BackendKind::Escl,
                    available: true,
                    detail: format!("eSCL / AirScan · {}", ep.base_url()),
                });
            }
            Err(_) => {
                // Keep explicitly saved URLs visible as offline so user knows they are configured.
                if extra_urls.iter().any(|u| {
                    EsclEndpoint::parse(u)
                        .ok()
                        .map(|e| e.base_url() == ep.base_url())
                        .unwrap_or(false)
                }) {
                    out.push(ScannerDescriptor {
                        id,
                        name: format!("Network Scanner ({})", ep.host),
                        vendor: "AirScan".into(),
                        backend: BackendKind::Escl,
                        available: false,
                        detail: format!("eSCL offline · {}", ep.base_url()),
                    });
                }
            }
        }
    }
    out
}

/// eSCL (AirScan / Mopria) flatbed scanner client.
pub struct EsclScanner {
    endpoint: EsclEndpoint,
    caps: ScannerCapabilities,
    max_width_300: u32,
    max_height_300: u32,
    supports_png: bool,
    supports_jpeg: bool,
}

impl EsclScanner {
    pub fn open(url: &str) -> Result<Self, ScanError> {
        let endpoint = EsclEndpoint::parse(url)?;
        let parsed = fetch_escl_capabilities(&endpoint)?;
        let bed_width_mm = (parsed.max_width_300 as f64 / ESCL_UNITS_PER_INCH) * MM_PER_INCH;
        let bed_height_mm = (parsed.max_height_300 as f64 / ESCL_UNITS_PER_INCH) * MM_PER_INCH;

        let caps = ScannerCapabilities {
            id: format!("escl:{}", endpoint.base_url()),
            name: format!("{} (AirScan)", parsed.make_and_model),
            vendor: parsed.manufacturer,
            backend: BackendKind::Escl,
            bed_width_mm,
            bed_height_mm,
            supported_dpis: parsed.supported_dpis,
            supports_16bit: parsed.supports_rgb48,
            icc_profile_path: None,
            bed_rotated_180: false,
        };

        Ok(Self {
            endpoint,
            caps,
            max_width_300: parsed.max_width_300,
            max_height_300: parsed.max_height_300,
            supports_png: parsed.supports_png,
            supports_jpeg: parsed.supports_jpeg,
        })
    }

    fn pick_dpi(&self, requested: u32) -> u32 {
        *self
            .caps
            .supported_dpis
            .iter()
            .min_by_key(|&&d| (d as i64 - requested as i64).abs())
            .unwrap_or(&requested)
    }

    fn execute_scan(
        &mut self,
        req: &ScanRequest,
        cancel: &AtomicBool,
        on_progress: &mut dyn FnMut(f32),
    ) -> Result<ScanImage, ScanError> {
        if cancel.load(Ordering::Acquire) {
            return Err(ScanError::Cancelled);
        }

        let rect = req
            .rect_mm
            .clamp_to_bed(self.caps.bed_width_mm, self.caps.bed_height_mm)?;
        let dpi = self.pick_dpi(req.dpi);
        let color_mode = if req.bit_depth == BitDepth::Bits16 && self.caps.supports_16bit {
            "RGB48"
        } else {
            "RGB24"
        };
        let doc_format = if self.supports_png {
            "image/png"
        } else if self.supports_jpeg {
            "image/jpeg"
        } else {
            "image/jpeg"
        };

        let x_off = ((rect.x_mm / MM_PER_INCH) * ESCL_UNITS_PER_INCH)
            .round()
            .clamp(0.0, (self.max_width_300.saturating_sub(10)) as f64) as u32;
        let y_off = ((rect.y_mm / MM_PER_INCH) * ESCL_UNITS_PER_INCH)
            .round()
            .clamp(0.0, (self.max_height_300.saturating_sub(10)) as f64) as u32;
        let width_300 = ((rect.width_mm / MM_PER_INCH) * ESCL_UNITS_PER_INCH)
            .round()
            .clamp(10.0, (self.max_width_300.saturating_sub(x_off)) as f64) as u32;
        let height_300 = ((rect.height_mm / MM_PER_INCH) * ESCL_UNITS_PER_INCH)
            .round()
            .clamp(10.0, (self.max_height_300.saturating_sub(y_off)) as f64) as u32;

        let intent = if req.preview { "Preview" } else { "Photo" };
        let xml_body = format!(
            concat!(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n",
                "<scan:ScanSettings xmlns:scan=\"http://schemas.hp.com/imaging/escl/2011/05/03\" ",
                "xmlns:pwg=\"http://www.pwg.org/schemas/2010/12/sm\">\n",
                "  <pwg:Version>2.0</pwg:Version>\n",
                "  <scan:Intent>{intent}</scan:Intent>\n",
                "  <pwg:ScanRegions>\n",
                "    <pwg:ScanRegion>\n",
                "      <pwg:ContentRegionUnits>escl:ThreeHundredthsOfInches</pwg:ContentRegionUnits>\n",
                "      <pwg:XOffset>{x_off}</pwg:XOffset>\n",
                "      <pwg:YOffset>{y_off}</pwg:YOffset>\n",
                "      <pwg:Width>{width_300}</pwg:Width>\n",
                "      <pwg:Height>{height_300}</pwg:Height>\n",
                "    </pwg:ScanRegion>\n",
                "  </pwg:ScanRegions>\n",
                "  <pwg:InputSource>Platen</pwg:InputSource>\n",
                "  <scan:ColorMode>{color_mode}</scan:ColorMode>\n",
                "  <scan:XResolution>{dpi}</scan:XResolution>\n",
                "  <scan:YResolution>{dpi}</scan:YResolution>\n",
                "  <pwg:DocumentFormat>{doc_format}</pwg:DocumentFormat>\n",
                "</scan:ScanSettings>\n"
            ),
            intent = intent,
            x_off = x_off,
            y_off = y_off,
            width_300 = width_300,
            height_300 = height_300,
            color_mode = color_mode,
            dpi = dpi,
            doc_format = doc_format,
        );

        on_progress(0.0);
        let create_resp = http_request(
            &self.endpoint.host,
            self.endpoint.port,
            &self.endpoint.host_header(),
            "POST",
            &self.endpoint.path_for("ScanJobs"),
            Some("text/xml"),
            xml_body.as_bytes(),
            Duration::from_secs(15),
            Some(cancel),
        )?;
        if create_resp.status != 201 && create_resp.status != 200 {
            return Err(ScanError::Protocol(format!(
                "eSCL POST ScanJobs rejected (HTTP {})",
                create_resp.status
            )));
        }

        let location = create_resp
            .headers
            .get("location")
            .cloned()
            .ok_or_else(|| ScanError::Protocol("eSCL ScanJobs missing Location header".into()))?;
        let job_path = resolve_job_path(&self.endpoint, &location);
        let next_doc_path = format!("{}/NextDocument", job_path.trim_end_matches('/'));

        on_progress(0.15);
        let started = Instant::now();
        let doc_bytes = loop {
            if cancel.load(Ordering::Acquire) {
                let _ = self.delete_job(&job_path);
                return Err(ScanError::Cancelled);
            }
            let res = http_request(
                &self.endpoint.host,
                self.endpoint.port,
                &self.endpoint.host_header(),
                "GET",
                &next_doc_path,
                None,
                &[],
                SCAN_MAX_WAIT,
                Some(cancel),
            );
            match res {
                Ok(resp) if resp.status >= 200 && resp.status < 300 => break resp.body,
                Ok(resp) if resp.status == 503 => {
                    if started.elapsed() > Duration::from_secs(30) {
                        let _ = self.delete_job(&job_path);
                        return Err(ScanError::Protocol(
                            "eSCL scanner remained busy (HTTP 503)".into(),
                        ));
                    }
                    std::thread::sleep(Duration::from_millis(250));
                }
                Ok(resp) => {
                    let _ = self.delete_job(&job_path);
                    return Err(ScanError::Protocol(format!(
                        "eSCL NextDocument failed (HTTP {})",
                        resp.status
                    )));
                }
                Err(ScanError::Cancelled) => {
                    let _ = self.delete_job(&job_path);
                    return Err(ScanError::Cancelled);
                }
                Err(e) => {
                    let _ = self.delete_job(&job_path);
                    return Err(e);
                }
            }
        };

        let _ = self.delete_job(&job_path);
        on_progress(0.9);

        let origin_mm = (
            (x_off as f64 / ESCL_UNITS_PER_INCH) * MM_PER_INCH,
            (y_off as f64 / ESCL_UNITS_PER_INCH) * MM_PER_INCH,
        );
        let dyn_img = image::load_from_memory(&doc_bytes)
            .map_err(|e| ScanError::Protocol(format!("failed to decode eSCL image: {e}")))?;
        let scan_img = match dyn_img {
            image::DynamicImage::ImageRgb16(rgb16) => {
                let (w, h) = rgb16.dimensions();
                ScanImage::new_rgb16(w, h, dpi as f64, origin_mm, rgb16.into_raw())
            }
            other => {
                let rgb8 = other.to_rgb8();
                let (w, h) = rgb8.dimensions();
                ScanImage::new_rgb8(w, h, dpi as f64, origin_mm, rgb8.into_raw())
            }
        };
        on_progress(1.0);
        Ok(scan_img)
    }

    fn delete_job(&self, job_path: &str) -> Result<(), ScanError> {
        let _ = http_request(
            &self.endpoint.host,
            self.endpoint.port,
            &self.endpoint.host_header(),
            "DELETE",
            job_path,
            None,
            &[],
            Duration::from_secs(2),
            None,
        );
        Ok(())
    }
}

fn resolve_job_path(endpoint: &EsclEndpoint, location: &str) -> String {
    let trimmed = location.trim();
    if let Some(rest) = trimmed
        .strip_prefix("http://")
        .or_else(|| trimmed.strip_prefix("https://"))
    {
        if let Some(idx) = rest.find('/') {
            return rest[idx..].to_string();
        }
    }
    if trimmed.starts_with('/') {
        trimmed.to_string()
    } else {
        endpoint.path_for(trimmed)
    }
}

impl FlatbedScanner for EsclScanner {
    fn capabilities(&self) -> ScannerCapabilities {
        self.caps.clone()
    }

    fn prescan(&mut self, dpi: u32) -> Result<ScanImage, ScanError> {
        let never = AtomicBool::new(false);
        self.prescan_with_progress(dpi, &never, &mut |_| {})
    }

    fn scan_region(&mut self, req: &ScanRequest) -> Result<ScanImage, ScanError> {
        let never = AtomicBool::new(false);
        self.scan_region_with_progress(req, &never, &mut |_| {})
    }

    fn prescan_cancellable(
        &mut self,
        dpi: u32,
        cancel: &AtomicBool,
    ) -> Result<ScanImage, ScanError> {
        self.prescan_with_progress(dpi, cancel, &mut |_| {})
    }

    fn prescan_with_progress(
        &mut self,
        dpi: u32,
        cancel: &AtomicBool,
        on_progress: &mut dyn FnMut(f32),
    ) -> Result<ScanImage, ScanError> {
        let req = ScanRequest {
            rect_mm: ScanRectMm::full_bed(self.caps.bed_width_mm, self.caps.bed_height_mm),
            dpi,
            bit_depth: BitDepth::Bits8,
            preview: true,
        };
        self.execute_scan(&req, cancel, on_progress)
    }

    fn scan_region_cancellable(
        &mut self,
        req: &ScanRequest,
        cancel: &AtomicBool,
    ) -> Result<ScanImage, ScanError> {
        self.scan_region_with_progress(req, cancel, &mut |_| {})
    }

    fn scan_region_with_progress(
        &mut self,
        req: &ScanRequest,
        cancel: &AtomicBool,
        on_progress: &mut dyn FnMut(f32),
    ) -> Result<ScanImage, ScanError> {
        self.execute_scan(req, cancel, on_progress)
    }

    fn close(&mut self) -> Result<(), ScanError> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn parses_escl_endpoint_variants() {
        let ep1 = EsclEndpoint::parse("192.168.1.42").unwrap();
        assert_eq!(ep1.base_url(), "http://192.168.1.42/eSCL");

        let ep2 = EsclEndpoint::parse("escl:http://192.168.1.42:8080/eSCL/").unwrap();
        assert_eq!(ep2.base_url(), "http://192.168.1.42:8080/eSCL");
        assert_eq!(ep2.path_for("ScannerCapabilities"), "/eSCL/ScannerCapabilities");
    }

    #[test]
    fn mock_escl_server_capabilities_and_subregion_scan() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();

        // Build a tiny valid 8x6 RGB PNG payload.
        let mut png_bytes = Vec::new();
        {
            let img = image::RgbImage::from_pixel(8, 6, image::Rgb([42, 128, 220]));
            let mut cur = std::io::Cursor::new(&mut png_bytes);
            img.write_to(&mut cur, image::ImageFormat::Png).unwrap();
        }
        let png_for_thread = png_bytes.clone();

        let server = std::thread::spawn(move || {
            for _ in 0..4 {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                let mut req_buf = [0u8; 4096];
                let n = stream.read(&mut req_buf).unwrap_or(0);
                let req_str = String::from_utf8_lossy(&req_buf[..n]);
                let first_line = req_str.lines().next().unwrap_or("");
                if first_line.starts_with("GET /eSCL/ScannerCapabilities") {
                    let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<scan:ScannerCapabilities xmlns:scan="http://schemas.hp.com/imaging/escl/2011/05/03" xmlns:pwg="http://www.pwg.org/schemas/2010/12/sm">
  <pwg:MakeAndModel>Mock Canon CanoScan LiDE 400</pwg:MakeAndModel>
  <scan:Manufacturer>Canon</scan:Manufacturer>
  <scan:Platen>
    <scan:PlatenInputCaps>
      <scan:MaxWidth>2550</scan:MaxWidth>
      <scan:MaxHeight>3508</scan:MaxHeight>
      <scan:SettingProfiles>
        <scan:SettingProfile>
          <scan:ColorModes><scan:ColorMode>RGB24</scan:ColorMode></scan:ColorModes>
          <scan:DocumentFormats><pwg:DocumentFormat>image/png</pwg:DocumentFormat></scan:DocumentFormats>
          <scan:SupportedResolutions>
            <scan:DiscreteResolutions>
              <scan:DiscreteResolution><scan:XResolution>100</scan:XResolution><scan:YResolution>100</scan:YResolution></scan:DiscreteResolution>
              <scan:DiscreteResolution><scan:XResolution>300</scan:XResolution><scan:YResolution>300</scan:YResolution></scan:DiscreteResolution>
            </scan:DiscreteResolutions>
          </scan:SupportedResolutions>
        </scan:SettingProfile>
      </scan:SettingProfiles>
    </scan:PlatenInputCaps>
  </scan:Platen>
</scan:ScannerCapabilities>"#;
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/xml\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        xml.len(),
                        xml
                    );
                    let _ = stream.write_all(resp.as_bytes());
                } else if first_line.starts_with("POST /eSCL/ScanJobs") {
                    let resp = format!(
                        "HTTP/1.1 201 Created\r\nLocation: http://{addr}/eSCL/ScanJobs/job-1\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    );
                    let _ = stream.write_all(resp.as_bytes());
                } else if first_line.starts_with("GET /eSCL/ScanJobs/job-1/NextDocument") {
                    // Use chunked transfer encoding to exercise the chunk decoder too.
                    let head = "HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n";
                    let _ = stream.write_all(head.as_bytes());
                    let chunk_hdr = format!("{:x}\r\n", png_for_thread.len());
                    let _ = stream.write_all(chunk_hdr.as_bytes());
                    let _ = stream.write_all(&png_for_thread);
                    let _ = stream.write_all(b"\r\n0\r\n\r\n");
                } else if first_line.starts_with("DELETE /eSCL/ScanJobs/job-1") {
                    let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                }
            }
        });

        let url = format!("http://{addr}/eSCL");
        let mut scanner = EsclScanner::open(&url).unwrap();
        let caps = scanner.capabilities();
        assert_eq!(caps.vendor, "Canon");
        assert!(caps.name.contains("CanoScan LiDE 400"));
        assert!((caps.bed_width_mm - 215.9).abs() < 0.2);
        assert_eq!(caps.supported_dpis, vec![100, 300]);

        let img = scanner
            .scan_region(&ScanRequest {
                rect_mm: ScanRectMm {
                    x_mm: 25.4,
                    y_mm: 50.8,
                    width_mm: 80.0,
                    height_mm: 100.0,
                },
                dpi: 300,
                bit_depth: BitDepth::Bits8,
                preview: false,
            })
            .unwrap();
        assert_eq!(img.width, 8);
        assert_eq!(img.height, 6);
        assert!((img.origin_mm.0 - 25.4).abs() < 0.2);
        assert!((img.origin_mm.1 - 50.8).abs() < 0.2);
        assert_eq!(img.pixel_rgb_f32(0, 0), [42.0, 128.0, 220.0]);

        let _ = server.join();
    }
}
