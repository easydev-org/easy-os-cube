// registry.rs — in-guest OCI registry client (Phase 2a: registry v2 over HTTP).
//
// Included from main.rs. Network access is a capability: the session receives
// the netstack TCP-terminal endpoints (`tcp-req-send` / `tcp-rep-recv`) and the
// caller grants a SharedRegion named `cube-out` for the produced CUBEIMG1 bytes
// (and `cube-image` for the runtime). The HTTP transport is deliberately small:
// one request per connection, HTTP/1.0, Connection: close.
//
// Phase 2a talks HTTP to a registry or to a host-side proxy (QEMU slirp:
// 10.0.2.2:PORT). In-guest TLS (2b) plugs under the same `http_get` hook.

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::rc::Rc;
use alloc::vec::Vec;
use easyrt as e;

const SOP_PULL_SIZE: u32 = 0x111;
const SOP_PULL: u32 = 0x110;

fn rd64b(b: &[u8], o: usize) -> u64 {
    if o + 8 > b.len() { return 0; }
    u64::from_le_bytes([b[o], b[o+1], b[o+2], b[o+3], b[o+4], b[o+5], b[o+6], b[o+7]])
}

// ---------------------------------------------------------------- HTTP ------
struct Http { req: u64, rep: u64, buf: Option<e::SharedBuffer> }

/// Transport/request context for the registry session (Phase 2b: HTTP or TLS,
/// optional CONNECT proxy, bearer-token auth and redirects).
#[derive(Clone)]
struct NetCtx {
    https: bool,
    proxy: Option<(u32, u16)>,
    dns: Option<(u32, u16)>,
    token: Option<Vec<u8>>,
}
impl NetCtx {
    fn resolve_host(&self, h: &[u8]) -> Option<u32> {
        if let Some(ip) = parse_ip(h) { return Some(ip); }
        let (d, dp) = self.dns?;
        dns_query(d, dp, h)
    }
}
impl Http {
    /// Construct an Http terminal client. Uses an out-param instead of
    /// returning Option<Http> by value: on x86_64-unknown-none rustc 1.99 the
    /// sret copy of Option<Http> (a struct with Drop) lost the endpoint ids.
    fn empty() -> Http { Http { req: 0, rep: 0, buf: None } }
    fn init(&mut self) -> bool {
        let req = match e::endpoint_named(b"tcp-req-send") { Some(v) => v, None => return false };
        let rep = match e::endpoint_named(b"tcp-rep-recv") { Some(v) => v, None => return false };
        let buf = match e::SharedBuffer::create(256 * 1024) { Some(b) => b, None => return false };
        self.req = req; self.rep = rep; self.buf = Some(buf);
        true
    }
    /// One HTTP/1.0 request over plain TCP; returns (status, headers, body).
    fn get_plain(&mut self, ip: u32, port: u16, host: &[u8], path: &[u8], auth: Option<&[u8]>) -> Option<crate::tls::Resp> {
        let mut spec = [0u8; 40];
        let pre = b"connect:";
        spec[..pre.len()].copy_from_slice(pre);
        let mut sl = pre.len();
        let oct = ip.to_le_bytes();
        for i in 0..4 {
            if i > 0 { spec[sl] = b'.'; sl += 1; }
            let mut v = oct[i];
            let mut d = [0u8; 3]; let mut n = 0usize;
            if v == 0 { d[0] = b'0'; n = 1; }
            while v > 0 { d[n] = b'0' + v % 10; n += 1; v /= 10; }
            for k in (0..n).rev() { spec[sl] = d[k]; sl += 1; }
        }
        spec[sl] = b':'; sl += 1;
        let mut pd = [0u8; 6]; let mut pn = 0usize; let mut pv = port;
        if pv == 0 { pd[0] = b'0'; pn = 1; }
        while pv > 0 { pd[pn] = b'0' + (pv % 10) as u8; pn += 1; pv /= 10; }
        for k in (0..pn).rev() { spec[sl] = pd[k]; sl += 1; }
        if !e::tcp_open(self.req, self.rep, &spec[..sl]) { e::console_write(b"[reg] open fail\n"); return None; }
        let mut tries = 0u64;
        while !e::tcp_connected(self.req, self.rep) {
            e::sleep(2); tries += 1;
            if tries > 1500 { e::console_write(b"[reg] connect timeout\n"); e::tcp_close(self.req, self.rep); return None; }
        }
        let mut req: Vec<u8> = Vec::new();
        req.extend_from_slice(b"GET "); req.extend_from_slice(path);
        req.extend_from_slice(b" HTTP/1.0\r\nHost: "); req.extend_from_slice(host);
        if let Some(a) = auth {
            req.extend_from_slice(b"\r\nAuthorization: Bearer "); req.extend_from_slice(a);
        }
        req.extend_from_slice(b"\r\nConnection: close\r\n\r\n");
        let mut off = 0usize;
        while off < req.len() {
            let b = self.buf.as_mut().unwrap();
            let n = core::cmp::min(req.len() - off, b.len());
            b.as_mut_slice()[..n].copy_from_slice(&req[off..off + n]);
            let w = e::tcp_write(self.req, self.rep, b, n);
            if w == 0 { e::sleep(1); } else { off += w as usize; }
        }
        let mut resp: Vec<u8> = Vec::new();
        let mut idle = 0u64;
        loop {
            let b = self.buf.as_mut().unwrap();
            let r = e::tcp_read(self.req, self.rep, b, b.len()) as usize;
            if r == 0 {
                idle += 1;
                if let Some(cl) = http_content_length(&resp) {
                    if resp.len() >= cl { break; }
                    if idle > 400000 { break; }
                } else if idle > 2000 { break; }
                e::yield_now();
                continue;
            }
            idle = 0;
            resp.extend_from_slice(&self.buf.as_ref().unwrap().as_slice()[..r]);
            if let Some(cl) = http_content_length(&resp) {
                if resp.len() >= cl { break; }
            }
            if resp.len() > (64 << 20) { break; }
        }
        e::tcp_close(self.req, self.rep);
        parse_http_full(&resp)
    }
    /// GET `path` from host:port (HTTP or HTTPS, following redirects, with
    /// bearer-token auth when challenged). Returns status/headers/body.
    fn get_ex(&mut self, ctx: &mut NetCtx, host: &[u8], port: u16, path: &[u8]) -> Option<crate::tls::Resp> {
        let mut cur_host = host.to_vec();
        let mut cur_port = port;
        let mut cur_path = path.to_vec();
        let mut try_auth = true;
        for hop in 0..4 {
            let ip = if ctx.proxy.is_some() {
                0
            } else {
                match ctx.resolve_host(&cur_host) {
                    Some(ip) => ip,
                    None => { e::console_write(b"[reg] resolve fail\n"); return None; }
                }
            };
            let auth = if cur_host == host { ctx.token.clone() } else { None };
            let resp = if ctx.https {
                let sni = cur_host.clone();
                let mut r = Vec::new();
                r.extend_from_slice(b"GET "); r.extend_from_slice(&cur_path);
                r.extend_from_slice(b" HTTP/1.1\r\nHost: "); r.extend_from_slice(&cur_host);
                if let Some(a) = auth.as_ref() {
                    r.extend_from_slice(b"\r\nAuthorization: Bearer "); r.extend_from_slice(a);
                }
                r.extend_from_slice(b"\r\nUser-Agent: easy-cube/0.1\r\nAccept: application/vnd.oci.image.index.v1+json, application/vnd.docker.distribution.manifest.list.v2+json, application/vnd.oci.image.manifest.v1+json, application/vnd.docker.distribution.manifest.v2+json, */*\r\nConnection: close\r\n\r\n");
                crate::tls::https_request(ip, cur_port, ctx.proxy, &sni, &r, 64 << 20)?
            } else {
                self.get_plain(ip, cur_port, &cur_host, &cur_path, auth.as_deref())?
            };
            match resp.status {
                200 => return Some(resp),
                401 if try_auth => {
                    try_auth = false;
                    if let Some(wa) = crate::tls::header(&resp.headers, b"www-authenticate") {
                        if !fetch_token(self, ctx, wa) { e::console_write(b"[reg] auth fail\n"); return None; }
                        continue;
                    }
                    return Some(resp);
                }
                301 | 302 | 303 | 307 | 308 => {
                    let loc = match crate::tls::header(&resp.headers, b"location") { Some(l) => l.to_vec(), None => return Some(resp) };
                    let l = if loc.starts_with(b"https://") { &loc[8..] } else if loc.starts_with(b"http://") { &loc[7..] } else { return Some(resp) };
                    let host_end = l.iter().position(|&c| c == b'/').unwrap_or(l.len());
                    let hostport = &l[..host_end];
                    let new_path = if host_end < l.len() { l[host_end..].to_vec() } else { b"/".to_vec() };
                    let (h, p) = match hostport.iter().rposition(|&c| c == b':') {
                        Some(ci) => {
                            let mut pv = 0u16;
                            for &c in &hostport[ci+1..] { if c.is_ascii_digit() { pv = pv * 10 + (c - b'0') as u16; } }
                            (hostport[..ci].to_vec(), pv)
                        }
                        None => (hostport.to_vec(), if loc.starts_with(b"https://") { 443 } else { 80 }),
                    };
                    if hop >= 3 { return Some(resp); }
                    cur_host = h; cur_port = p; cur_path = new_path;
                    try_auth = false;
                }
                _ => return Some(resp),
            }
        }
        None
    }
    /// GET a path, return the body when the final status is 200.
    fn get(&mut self, ctx: &mut NetCtx, host: &[u8], port: u16, path: &[u8]) -> Option<Vec<u8>> {
        let r = self.get_ex(ctx, host, port, path)?;
        if r.status == 200 { Some(r.body) } else {
            e::console_write(b"[reg] http "); putn(r.status); e::console_write(b"\n");
            None
        }
    }
}

fn parse_http_full(resp: &[u8]) -> Option<crate::tls::Resp> {
    let he = {
        let mut i = 0usize;
        let mut h = None;
        while i + 3 < resp.len() {
            if resp[i] == b'\r' && resp[i+1] == b'\n' && resp[i+2] == b'\r' && resp[i+3] == b'\n' { h = Some(i + 4); break; }
            i += 1;
        }
        h?
    };
    let head = &resp[..he - 4];
    let mut lines = head.split(|&c| c == b'\n');
    let sl = lines.next()?.strip_suffix(b"\r").unwrap_or(&[]);
    let mut parts = sl.split(|&c| c == b' ');
    let _ = parts.next()?;
    let sc = parts.next()?;
    if sc.len() < 3 { return None; }
    let status = (sc[0] - b'0') as u64 * 100 + (sc[1] - b'0') as u64 * 10 + (sc[2] - b'0') as u64;
    let mut headers = Vec::new();
    for l in lines {
        let l = l.strip_suffix(b"\r").unwrap_or(l);
        if l.is_empty() { continue; }
        if let Some(c) = l.iter().position(|&c| c == b':') {
            headers.push((l[..c].to_vec(), l[c+1..].to_vec()));
        }
    }
    Some(crate::tls::Resp { status, headers, body: resp[he..].to_vec() })
}

/// Parse a WWW-Authenticate: Bearer challenge, fetch a token from `realm`, and
/// store it in `ctx.token`. URL-encodes the `scope` value.
fn fetch_token(http: &mut Http, ctx: &mut NetCtx, wa: &[u8]) -> bool {
    if !wa.starts_with(b"Bearer") && !wa.starts_with(b"bearer") { return false; }
    let mut realm = Vec::new();
    let mut service = Vec::new();
    let mut scope = Vec::new();
    let mut i = 0usize;
    // Skip the auth scheme token ("Bearer").
    while i < wa.len() && wa[i] != b' ' { i += 1; }
    while i < wa.len() {
        while i < wa.len() && (wa[i] == b' ' || wa[i] == b',') { i += 1; }
        let ks = i;
        while i < wa.len() && wa[i] != b'=' && wa[i] != b',' { i += 1; }
        let key = &wa[ks..i];
        if i >= wa.len() || wa[i] != b'=' { continue; }
        i += 1;
        let val;
        if i < wa.len() && wa[i] == b'"' {
            i += 1;
            let vs = i;
            while i < wa.len() && wa[i] != b'"' { i += 1; }
            val = &wa[vs..i];
            if i < wa.len() { i += 1; }
        } else {
            let vs = i;
            while i < wa.len() && wa[i] != b',' { i += 1; }
            val = &wa[vs..i];
        }
        if key == b"realm" { realm = val.to_vec(); }
        else if key == b"service" { service = val.to_vec(); }
        else if key == b"scope" { scope = val.to_vec(); }
    }
    let rest = if realm.starts_with(b"https://") { &realm[8..] } else if realm.starts_with(b"http://") { &realm[7..] } else { return false; };
    let https_realm = realm.starts_with(b"https://");
    let slash = rest.iter().position(|&c| c == b'/').unwrap_or(rest.len());
    let hostport = &rest[..slash];
    let path = if slash < rest.len() { &rest[slash..] } else { b"/" };
    let (h, p) = match hostport.iter().rposition(|&c| c == b':') {
        Some(ci) => {
            let mut pv = 0u16;
            for &c in &hostport[ci+1..] { if c.is_ascii_digit() { pv = pv * 10 + (c - b'0') as u16; } }
            (hostport[..ci].to_vec(), pv)
        }
        None => (hostport.to_vec(), if https_realm { 443 } else { 80 }),
    };
    let mut url = path.to_vec();
    let mut sep = if path.contains(&b'?') { b'&' } else { b'?' };
    if !service.is_empty() {
        url.push(sep); sep = b'&';
        url.extend_from_slice(b"service="); url.extend_from_slice(&service);
    }
    if !scope.is_empty() {
        url.push(sep);
        url.extend_from_slice(b"scope=");
        for &c in scope.iter() {
            if c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.' | b'~') { url.push(c); }
            else if c == b':' { url.extend_from_slice(b"%3A"); }
            else {
                const HEX: &[u8; 16] = b"0123456789ABCDEF";
                url.push(b'%'); url.push(HEX[(c >> 4) as usize]); url.push(HEX[(c & 15) as usize]);
            }
        }
    }
    let body = if https_realm {
        let ip = if ctx.proxy.is_some() { 0 } else { match ctx.resolve_host(&h) { Some(x) => x, None => { return false } } };
        let mut req = Vec::new();
        req.extend_from_slice(b"GET "); req.extend_from_slice(&url);
        req.extend_from_slice(b" HTTP/1.1\r\nHost: "); req.extend_from_slice(&h);
        req.extend_from_slice(b"\r\nUser-Agent: easy-cube/0.1\r\nAccept: application/json\r\nConnection: close\r\n\r\n");
        match crate::tls::https_request(ip, p, ctx.proxy, &h, &req, 1 << 20) {
            Some(r) if r.status == 200 => r.body,
            _ => { e::console_write(b"[reg] token http fail\n"); return false; }
        }
    } else {
        let ip = if ctx.proxy.is_some() { 0 } else { match ctx.resolve_host(&h) { Some(x) => x, None => return false } };
        match http.get_plain(ip, p, &h, &url, None) {
            Some(r) if r.status == 200 => r.body,
            _ => return false,
        }
    };
    let j = match parse_json(&body) { Some(j) => j, None => { e::console_write(b"[reg] token json fail\n"); return false; } };
    let tok = j.get(b"token").or_else(|| j.get(b"access_token")).map(|v| v.s().to_vec()).unwrap_or_default();
    if tok.is_empty() { e::console_write(b"[reg] token missing\n"); return false; }
    ctx.token = Some(tok);
    true
}

fn putn(mut v: u64) {
    let mut b = [0u8; 20]; let mut n = 0usize;
    if v == 0 { b[0] = b'0'; n = 1; }
    while v > 0 { b[n] = b'0' + (v % 10) as u8; n += 1; v /= 10; }
    for i in 0..n { e::console_put(b[n - 1 - i]); }
}

fn http_content_length(resp: &[u8]) -> Option<usize> {
    let mut h = 0usize;
    let mut hend = None;
    while h + 3 < resp.len() {
        if resp[h] == b'\r' && resp[h+1] == b'\n' && resp[h+2] == b'\r' && resp[h+3] == b'\n' { hend = Some(h + 4); break; }
        h += 1;
    }
    let hend = hend?;
    let body_off = hend;
    let head = &resp[..hend];
    let mut i = 0usize;
    while i + 15 <= head.len() {
        if head[i..].len() >= 15 && head[i..i+15].eq_ignore_ascii_case(b"Content-Length:") {
            let mut j = i + 15;
            while j < head.len() && (head[j] == b' ' || head[j] == b'\t') { j += 1; }
            let mut v = 0usize;
            while j < head.len() && head[j].is_ascii_digit() { v = v * 10 + (head[j] - b'0') as usize; j += 1; }
            return Some(body_off + v);
        }
        i += 1;
    }
    None
}

fn parse_http(resp: &[u8]) -> Option<(u64, Vec<u8>)> {
    let mut i = 0usize;
    // status line: HTTP/1.x NNN
    let mut sp = 0usize; let mut cnt = 0usize;
    while i < resp.len() {
        if resp[i] == b' ' { cnt += 1; if cnt == 1 { sp = i + 1; break; } }
        i += 1;
    }
    if sp == 0 || sp + 3 > resp.len() { return None; }
    let code = (resp[sp] - b'0') as u64 * 100 + (resp[sp+1] - b'0') as u64 * 10 + (resp[sp+2] - b'0') as u64;
    // find \r\n\r\n
    let mut h = 0usize;
    while h + 3 < resp.len() {
        if resp[h] == b'\r' && resp[h+1] == b'\n' && resp[h+2] == b'\r' && resp[h+3] == b'\n' { h += 4; break; }
        h += 1;
    }
    if h == 0 { return None; }
    Some((code, resp[h..].to_vec()))
}

// ---------------------------------------------------------------- JSON ------
// Minimal recursive-descent JSON reader over a byte slice. Only what the OCI
// manifest/config need: objects, arrays, strings, numbers, literals.

#[derive(Clone)]
enum JVal {
    Null,
    Bool(bool),
    Num(i64),
    Str(Vec<u8>),
    Arr(Vec<JVal>),
    Obj(Vec<(Vec<u8>, JVal)>),
}

impl JVal {
    fn get(&self, k: &[u8]) -> Option<&JVal> {
        if let JVal::Obj(m) = self {
            for (kk, v) in m.iter() { if kk.last() == Some(&b'"') { /* unreachable */ } }
            for (kk, v) in m.iter() {
                let mut a = 0usize; let mut b = kk.len();
                if a < b && kk[a] == b'"' { a += 1; }
                if b > a && kk[b-1] == b'"' { b -= 1; }
                if &kk[a..b] == k { return Some(v); }
            }
        }
        None
    }
    fn s(&self) -> &[u8] { if let JVal::Str(s) = self { s } else { b"" } }
    fn arr(&self) -> &[JVal] { if let JVal::Arr(a) = self { a } else { &[] } }
}

struct JP<'a> { b: &'a [u8], i: usize }

impl<'a> JP<'a> {
    fn ws(&mut self) { while self.i < self.b.len() && matches!(self.b[self.i], b' '|b'\n'|b'\r'|b'\t') { self.i += 1; } }
    fn val(&mut self) -> Option<JVal> {
        self.ws();
        if self.i >= self.b.len() { return None; }
        match self.b[self.i] {
            b'{' => self.obj(), b'[' => self.arr(),
            b'"' => self.str().map(JVal::Str),
            b't' => { self.i += 4; Some(JVal::Bool(true)) }
            b'f' => { self.i += 5; Some(JVal::Bool(false)) }
            b'n' => { self.i += 4; Some(JVal::Null) }
            _ => self.num(),
        }
    }
    fn str(&mut self) -> Option<Vec<u8>> {
        if self.b.get(self.i) != Some(&b'"') { return None; }
        self.i += 1;
        let mut s = Vec::new();
        while self.i < self.b.len() {
            let c = self.b[self.i]; self.i += 1;
            if c == b'"' { return Some(s); }
            if c == b'\\' && self.i < self.b.len() {
                let e = self.b[self.i]; self.i += 1;
                match e {
                    b'n' => s.push(b'\n'), b't' => s.push(b'\t'), b'r' => s.push(b'\r'),
                    b'u' => { if self.i + 4 <= self.b.len() { self.i += 4; } s.push(b'?'); }
                    _ => s.push(e),
                }
            } else { s.push(c); }
        }
        None
    }
    fn num(&mut self) -> Option<JVal> {
        let st = self.i;
        while self.i < self.b.len() && matches!(self.b[self.i], b'-'|b'+'|b'0'..=b'9'|b'.'|b'e'|b'E') { self.i += 1; }
        if self.i == st { return None; }
        let mut neg = false; let mut v = 0i64; let mut p = st;
        if self.b[p] == b'-' { neg = true; p += 1; }
        while p < self.i && self.b[p].is_ascii_digit() { v = v * 10 + (self.b[p] - b'0') as i64; p += 1; }
        Some(JVal::Num(if neg { -v } else { v }))
    }
    fn obj(&mut self) -> Option<JVal> {
        self.i += 1;
        let mut m = Vec::new();
        loop {
            self.ws();
            if self.b.get(self.i) == Some(&b'}') { self.i += 1; return Some(JVal::Obj(m)); }
            let k = self.str()?;
            self.ws();
            if self.b.get(self.i) != Some(&b':') { return None; }
            self.i += 1;
            let v = self.val()?;
            m.push((k, v));
            self.ws();
            match self.b.get(self.i) {
                Some(b',') => { self.i += 1; }
                Some(b'}') => { self.i += 1; return Some(JVal::Obj(m)); }
                _ => return None,
            }
        }
    }
    fn arr(&mut self) -> Option<JVal> {
        self.i += 1;
        let mut a = Vec::new();
        loop {
            self.ws();
            if self.b.get(self.i) == Some(&b']') { self.i += 1; return Some(JVal::Arr(a)); }
            let v = self.val()?;
            a.push(v);
            self.ws();
            match self.b.get(self.i) {
                Some(b',') => { self.i += 1; }
                Some(b']') => { self.i += 1; return Some(JVal::Arr(a)); }
                _ => return None,
            }
        }
    }
}

fn parse_json(b: &[u8]) -> Option<JVal> {
    let mut p = JP { b, i: 0 };
    p.val()
}

// ---------------------------------------------------------------- gzip ------
// Gunzip a gzip container (RFC 1952) using miniz_oxide's raw inflate.
pub fn gunzip_pub(d: &[u8]) -> Option<Vec<u8>> { gunzip(d) }
// A minimal bump allocator is used in this crate (no free), so large layer
// buffers are recycled through a single scratch vector instead of allocating
// fresh copies on every gunzip/tar step.
static mut DECOMP: Option<Vec<u8>> = None;
pub use crate::roots::ROOTS_GZ_B64;
fn gunzip(d: &[u8]) -> Option<Vec<u8>> {
    if d.len() < 18 || d[0] != 0x1f || d[1] != 0x8b || d[2] != 8 { return None; }
    let flg = d[3];
    let mut i = 10usize;
    if flg & 4 != 0 { if i + 2 > d.len() { return None; } let xl = u16::from_le_bytes([d[i], d[i+1]]) as usize; i += 2 + xl; }
    if flg & 8 != 0 { while i < d.len() && d[i] != 0 { i += 1; } i += 1; }
    if flg & 16 != 0 { while i < d.len() && d[i] != 0 { i += 1; } i += 1; }
    if flg & 2 != 0 { i += 2; }
    if i + 8 > d.len() { return None; }
    let isize_v = u32::from_le_bytes([d[d.len()-4], d[d.len()-3], d[d.len()-2], d[d.len()-1]]) as usize;
    let body = &d[i..d.len() - 8];
    let limit = if isize_v > 0 { isize_v } else { 64 << 20 };
    miniz_oxide::inflate::decompress_to_vec_with_limit(body, limit).ok()
}

// ---------------------------------------------------------------- sha256 ----
// Pure-Rust SHA-256 (no_std) used to verify manifest/config/layer digests against
// the OCI `sha256:<hex>` strings from the manifest.
fn sha256(data: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a2f98,0x71374491,0xb5c0fbcf,0xe9b5dba5,0x3956c25b,0x59f111f1,0x923f82a4,0xab1c5ed5,
        0xd807aa98,0x12835b01,0x243185be,0x550c7dc3,0x72be5d74,0x80deb1fe,0x9bdc06a7,0xc19bf174,
        0xe49b69c1,0xefbe4786,0x0fc19dc6,0x240ca1cc,0x2de92c6f,0x4a7484aa,0x5cb0a9dc,0x76f988da,
        0x983e5152,0xa831c66d,0xb00327c8,0xbf597fc7,0xc6e00bf3,0xd5a79147,0x06ca6351,0x14292967,
        0x27b70a85,0x2e1b2138,0x4d2c6dfc,0x53380d13,0x650a7354,0x766a0abb,0x81c2c92e,0x92722c85,
        0xa2bfe8a1,0xa81a664b,0xc24b8b70,0xc76c51a3,0xd192e819,0xd6990624,0xf40e3585,0x106aa070,
        0x19a4c116,0x1e376c08,0x2748774c,0x34b0bcb5,0x391c0cb3,0x4ed8aa4a,0x5b9cca4f,0x682e6ff3,
        0x748f82ee,0x78a5636f,0x84c87814,0x8cc70208,0x90befffa,0xa4506ceb,0xbef9a3f7,0xc67178f2];
    let mut h: [u32; 8] = [0x6a09e667,0xbb67ae85,0x3c6ef372,0xa54ff53a,0x510e527f,0x9b05688c,0x1f83d9ab,0x5be0cd19];
    let bit_len = (data.len() as u64) * 8;
    // process full 64-byte blocks
    let mut pos = 0usize;
    let mut block = [0u8; 64];
    let mut w = [0u32; 64];
    while pos + 64 <= data.len() {
        block.copy_from_slice(&data[pos..pos + 64]);
        compress(&mut h, &block, &mut w);
        pos += 64;
    }
    // one or two padding blocks
    let rem = data.len() - pos;
    let mut pad = [0u8; 128];
    pad[..rem].copy_from_slice(&data[pos..]);
    pad[rem] = 0x80;
    let padlen = if rem < 56 { 64 } else { 128 };
    let bl = bit_len.to_be_bytes();
    pad[padlen - 8..padlen].copy_from_slice(&bl);
    for b in (0..padlen).step_by(64) {
        block.copy_from_slice(&pad[b..b + 64]);
        compress(&mut h, &block, &mut w);
    }
    let mut out = [0u8; 32];
    for i in 0..8 { out[i*4..i*4+4].copy_from_slice(&h[i].to_be_bytes()); }
    out
}
fn compress(h: &mut [u32; 8], block: &[u8; 64], w: &mut [u32; 64]) {
    for i in 0..16 {
        w[i] = u32::from_be_bytes([block[i*4], block[i*4+1], block[i*4+2], block[i*4+3]]);
    }
    for i in 16..64 {
        let s0 = w[i-15].rotate_right(7) ^ w[i-15].rotate_right(18) ^ (w[i-15] >> 3);
        let s1 = w[i-2].rotate_right(17) ^ w[i-2].rotate_right(19) ^ (w[i-2] >> 10);
        w[i] = w[i-16].wrapping_add(s0).wrapping_add(w[i-7]).wrapping_add(s1);
    }
    let (mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh) = (h[0], h[1], h[2], h[3], h[4], h[5], h[6], h[7]);
    const K: [u32; 64] = [
        0x428a2f98,0x71374491,0xb5c0fbcf,0xe9b5dba5,0x3956c25b,0x59f111f1,0x923f82a4,0xab1c5ed5,
        0xd807aa98,0x12835b01,0x243185be,0x550c7dc3,0x72be5d74,0x80deb1fe,0x9bdc06a7,0xc19bf174,
        0xe49b69c1,0xefbe4786,0x0fc19dc6,0x240ca1cc,0x2de92c6f,0x4a7484aa,0x5cb0a9dc,0x76f988da,
        0x983e5152,0xa831c66d,0xb00327c8,0xbf597fc7,0xc6e00bf3,0xd5a79147,0x06ca6351,0x14292967,
        0x27b70a85,0x2e1b2138,0x4d2c6dfc,0x53380d13,0x650a7354,0x766a0abb,0x81c2c92e,0x92722c85,
        0xa2bfe8a1,0xa81a664b,0xc24b8b70,0xc76c51a3,0xd192e819,0xd6990624,0xf40e3585,0x106aa070,
        0x19a4c116,0x1e376c08,0x2748774c,0x34b0bcb5,0x391c0cb3,0x4ed8aa4a,0x5b9cca4f,0x682e6ff3,
        0x748f82ee,0x78a5636f,0x84c87814,0x8cc70208,0x90befffa,0xa4506ceb,0xbef9a3f7,0xc67178f2];
    for i in 0..64 {
        let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
        let ch = (e & f) ^ ((!e) & g);
        let t1 = hh.wrapping_add(s1).wrapping_add(ch).wrapping_add(K[i]).wrapping_add(w[i]);
        let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
        let maj = (a & b) ^ (a & c) ^ (b & c);
        let t2 = s0.wrapping_add(maj);
        hh = g; g = f; f = e; e = d.wrapping_add(t1); d = c; c = b; b = a; a = t1.wrapping_add(t2);
    }
    h[0] = h[0].wrapping_add(a); h[1] = h[1].wrapping_add(b); h[2] = h[2].wrapping_add(c); h[3] = h[3].wrapping_add(d);
    h[4] = h[4].wrapping_add(e); h[5] = h[5].wrapping_add(f); h[6] = h[6].wrapping_add(g); h[7] = h[7].wrapping_add(hh);
}
/// Verify `data` against an OCI digest string `sha256:<64 hex>`.
fn verify_digest(data: &[u8], digest: &[u8]) -> bool {
    if !digest.starts_with(b"sha256:") || digest.len() < 71 { return false; }
    let got = sha256(data);
    let hex = b"0123456789abcdef";
    let mut want = [0u8; 64];
    for i in 0..32 { want[i*2] = hex[(got[i] >> 4) as usize]; want[i*2+1] = hex[(got[i] & 15) as usize]; }
    &digest[7..71] == &want[..]
}

// ---------------------------------------------------------------- overlay ---
pub const K_FILE: u8 = 0;
pub const K_DIR: u8 = 1;
pub const K_SYM: u8 = 2;

pub struct Node { pub path: Vec<u8>, pub kind: u8, pub mode: u32, pub data: Rc<Vec<u8>> }

pub struct Tree {
    pub idx: BTreeMap<Vec<u8>, usize>,
    pub nodes: Vec<Node>,
    pub white: BTreeSet<Vec<u8>>,
}

fn parent_of(p: &[u8]) -> Vec<u8> {
    if p.len() <= 1 { return b"/".to_vec(); }
    match p.iter().rposition(|&c| c == b'/') {
        Some(0) | None => b"/".to_vec(),
        Some(i) => p[..i].to_vec(),
    }
}

pub fn norm(p: &[u8]) -> Vec<u8> {
    let mut comps: Vec<&[u8]> = Vec::new();
    for c in p.split(|&c| c == b'/') {
        if c.is_empty() || c == b"." { continue; }
        if c == b".." { comps.pop(); continue; }
        comps.push(c);
    }
    if comps.is_empty() { return b"/".to_vec(); }
    let mut out = Vec::new();
    for c in comps { out.push(b'/'); out.extend_from_slice(c); }
    out
}

impl Tree {
    pub fn new() -> Tree {
        let mut t = Tree { idx: BTreeMap::new(), nodes: Vec::new(), white: BTreeSet::new() };
        t.put(b"/", K_DIR, 0o040755, Rc::new(Vec::new()));
        t
    }
    pub fn put(&mut self, path: &[u8], kind: u8, mode: u32, data: Rc<Vec<u8>>) -> usize {
        self.put_rc(path, kind, mode, data)
    }
    pub fn put_rc(&mut self, path: &[u8], kind: u8, mode: u32, data: Rc<Vec<u8>>) -> usize {
        self.white.remove(path);
        let p = path.to_vec();
        if let Some(&i) = self.idx.get(&p) { self.nodes[i].kind = kind; self.nodes[i].mode = mode; self.nodes[i].data = data; return i; }
        // Implicit parent directories.
        let mut cur = p.clone();
        loop {
            let par = parent_of(&cur);
            if par == cur { break; }
            if !self.idx.contains_key(&par) {
                let pi = self.nodes.len();
                self.nodes.push(Node { path: par.clone(), kind: K_DIR, mode: 0o040755, data: Rc::new(Vec::new()) });
                self.idx.insert(par.clone(), pi);
            }
            cur = par;
        }
        let i = self.nodes.len();
        self.nodes.push(Node { path: p.clone(), kind, mode, data });
        self.idx.insert(p, i);
        i
    }
    fn remove(&mut self, path: &[u8]) {
        let pfx = if path == b"/" { b"/".to_vec() } else { let mut p = path.to_vec(); p.push(b'/'); p };
        let victims: Vec<Vec<u8>> = self.idx.keys().filter(|k| k.as_slice() == path || k.starts_with(&pfx)).cloned().collect();
        for v in victims { self.idx.remove(&v); }
        self.white.insert(path.to_vec());
    }
    fn is_white(&self, path: &[u8]) -> bool {
        if self.white.contains(path) { return true; }
        let mut cur = path.to_vec();
        loop {
            let p = parent_of(&cur);
            if p == cur { return false; }
            if self.white.contains(&p) { return true; }
            cur = p;
        }
    }
}

fn octal(b: &[u8]) -> u64 {
    let mut v = 0u64;
    for &c in b {
        if c >= b'0' && c <= b'7' { v = v * 8 + (c - b'0') as u64; } else if c == 0 || c == b' ' { break; }
    }
    v
}

fn cstr(b: &[u8]) -> Vec<u8> {
    let n = b.iter().position(|&c| c == 0).unwrap_or(b.len());
    b[..n].to_vec()
}

/// Apply one (already decompressed) tar layer to the tree.
fn apply_tar(tree: &mut Tree, tar: &[u8]) {
    // Pass 1: whiteouts.
    let mut off = 0usize;
    while off + 512 <= tar.len() {
        let h = &tar[off..off + 512];
        if h.iter().all(|&c| c == 0) { break; }
        let size = octal(&h[124..136]) as usize;
        let typeflag = h[156];
        let name = cstr(&h[0..100]);
        let prefix = cstr(&h[345..500]);
        let mut full = Vec::new();
        if !prefix.is_empty() { full.extend_from_slice(&prefix); full.push(b'/'); }
        full.extend_from_slice(&name);
        let path = norm(&full);
        let base: &[u8] = path.rsplit(|&c| c == b'/').next().unwrap_or(&path);
        if typeflag == b'0' || typeflag == 0 || typeflag == b'5' {
            if base == b".wh..wh..opq" {
                let par = parent_of(&path);
                let pfx = if par == b"/" { b"/".to_vec() } else { let mut p = par.clone(); p.push(b'/'); p };
                let victims: Vec<Vec<u8>> = tree.idx.keys().filter(|k| k.as_slice() != par.as_slice() && (par == b"/" || k.starts_with(&pfx))).cloned().collect();
                for v in victims { tree.idx.remove(&v); }
            } else if base.starts_with(b".wh.") {
                let par = parent_of(&path);
                let mut tgt = if par == b"/" { Vec::new() } else { par.clone() };
                if tgt.last() != Some(&b'/') { tgt.push(b'/'); }
                tgt.extend_from_slice(&base[4..]);
                tree.remove(&tgt);
            }
        }
        off = (off + 512 + ((size + 511) & !511) + 511) & !511;
    }
    // Pass 2: entries.
    let mut off = 0usize;
    while off + 512 <= tar.len() {
        let h = &tar[off..off + 512];
        if h.iter().all(|&c| c == 0) { break; }
        let size = octal(&h[124..136]) as usize;
        let mode = octal(&h[100..108]) as u32;
        let typeflag = h[156];
        let name = cstr(&h[0..100]);
        let prefix = cstr(&h[345..500]);
        let mut full = Vec::new();
        if !prefix.is_empty() { full.extend_from_slice(&prefix); full.push(b'/'); }
        full.extend_from_slice(&name);
        let path = norm(&full);
        let base: &[u8] = path.rsplit(|&c| c == b'/').next().unwrap_or(&path);
        let data_st = off + 512;
        let data = if data_st + size <= tar.len() { &tar[data_st..data_st + size] } else { &[][..] };
        if !(base.starts_with(b".wh.")) {
            match typeflag {
                b'5' | b'1' if typeflag == b'5' => { tree.put(&path, K_DIR, mode | 0o040000, Rc::new(Vec::new())); }
                b'0' | 0 => { tree.put(&path, K_FILE, mode | 0o100000, Rc::new(data.to_vec())); }
                b'2' => {
                    let link = cstr(&h[157..257]);
                    tree.put(&path, K_SYM, mode | 0o120000, Rc::new(link));
                }
                b'1' => {
                    let link = norm(&cstr(&h[157..257]));
                    let src: Rc<Vec<u8>> = tree.idx.get(&link).map(|&i| tree.nodes[i].data.clone()).unwrap_or_else(|| Rc::new(Vec::new()));
                    tree.put(&path, K_FILE, mode | 0o100000, src);
                }
                _ => {}
            }
        }
        off = (off + 512 + ((size + 511) & !511) + 511) & !511;
    }
}

/// Pack the tree as CUBEIMG1 into `out`; returns the byte length or 0.
pub fn pack_tree(tree: &Tree, out: &mut [u8]) -> usize {
    // Entries in path order ("/" included from the tree).
    let items: Vec<(&Vec<u8>, usize)> = tree.idx.iter().map(|(p, &i)| (p, i)).collect();
    let n = items.len();
    let table_off = 32usize;
    let path_off = (table_off + n * 24 + 7) & !7;
    let mut paths: Vec<u8> = Vec::new();
    let mut poffs: Vec<(u32, u32)> = Vec::new();
    for (p, _) in items.iter() {
        poffs.push(((path_off + paths.len()) as u32, p.len() as u32));
        paths.extend_from_slice(p);
    }
    let data_off = (path_off + paths.len() + 7) & !7;
    // Deduplicate hardlinked data: nodes sharing the same Rc buffer (same
    // pointer) reuse one data_off, so the image stores each inode once.
    let mut seen: BTreeMap<usize, (u32, u32)> = BTreeMap::new(); // rc ptr -> (off, len)
    let mut doffs: Vec<u32> = Vec::with_capacity(n);
    let mut lens: Vec<u32> = Vec::with_capacity(n);
    let mut write_blob: Vec<bool> = Vec::with_capacity(n);
    let mut doff = data_off as u32;
    for &(_, i) in items.iter() {
        let nd = &tree.nodes[i];
        let sz = nd.data.len() as u32;
        if sz > 0 {
            let key = Rc::as_ptr(&nd.data) as usize;
            if let Some(&(off, l)) = seen.get(&key) {
                doffs.push(off); lens.push(l); write_blob.push(false);
                continue;
            }
            seen.insert(key, (doff, sz));
            doffs.push(doff); lens.push(sz); write_blob.push(true);
            doff = doff.checked_add(sz).unwrap_or(doff);
        } else {
            doffs.push(doff); lens.push(0); write_blob.push(false);
        }
    }
    let total = doff as usize;
    if total > out.len() { return 0; }
    out[0..8].copy_from_slice(b"CUBEIMG1");
    out[8..12].copy_from_slice(&(n as u32).to_le_bytes());
    out[12..16].copy_from_slice(&(table_off as u32).to_le_bytes());
    out[16..20].copy_from_slice(&(data_off as u32).to_le_bytes());
    out[20..24].copy_from_slice(&0u32.to_le_bytes());
    out[24..32].copy_from_slice(&0u64.to_le_bytes());
    for (k, &(_, idx)) in items.iter().enumerate() {
        let nd = &tree.nodes[idx];
        let o = table_off + k * 24;
        let (po, pl) = poffs[k];
        out[o..o+4].copy_from_slice(&po.to_le_bytes());
        out[o+4..o+8].copy_from_slice(&pl.to_le_bytes());
        out[o+8] = nd.kind; out[o+9] = 0; out[o+10] = 0; out[o+11] = 0;
        out[o+12..o+16].copy_from_slice(&nd.mode.to_le_bytes());
        out[o+16..o+20].copy_from_slice(&lens[k].to_le_bytes());
        out[o+20..o+24].copy_from_slice(&doffs[k].to_le_bytes());
    }
    if path_off + paths.len() <= out.len() { out[path_off..path_off + paths.len()].copy_from_slice(&paths); }
    let mut written: BTreeSet<usize> = BTreeSet::new();
    for (k, &(_, idx)) in items.iter().enumerate() {
        if !write_blob[k] { continue; }
        let key = Rc::as_ptr(&tree.nodes[idx].data) as usize;
        if !written.insert(key) { continue; }
        let d: &Vec<u8> = &tree.nodes[idx].data;
        let dp = doffs[k] as usize;
        if dp + d.len() <= out.len() { out[dp..dp + d.len()].copy_from_slice(&d[..]); }
    }
    total
}

/// Parse a CUBEIMG1 image back into a Tree (for the builder). Returns None on
/// malformed input.
pub fn parse_cubeimg(b: &[u8]) -> Option<Tree> {
    if b.len() < 32 || &b[0..8] != b"CUBEIMG1" { return None; }
    let n = u32::from_le_bytes([b[8], b[9], b[10], b[11]]) as usize;
    let tbl = u32::from_le_bytes([b[12], b[13], b[14], b[15]]) as usize;
    if tbl + n * 24 > b.len() || n > 200_000 { return None; }
    let mut t = Tree::new();
    // Hardlinked entries share (data_off, size): share one Rc allocation.
    let mut shared: BTreeMap<(usize, usize), Rc<Vec<u8>>> = BTreeMap::new();
    for i in 0..n {
        let o = tbl + i * 24;
        let po = u32::from_le_bytes([b[o],b[o+1],b[o+2],b[o+3]]) as usize;
        let pl = u32::from_le_bytes([b[o+4],b[o+5],b[o+6],b[o+7]]) as usize;
        let kind = b[o + 8];
        let mode = u32::from_le_bytes([b[o+12],b[o+13],b[o+14],b[o+15]]);
        let sz = u32::from_le_bytes([b[o+16],b[o+17],b[o+18],b[o+19]]) as usize;
        let dof = u32::from_le_bytes([b[o+20],b[o+21],b[o+22],b[o+23]]) as usize;
        if po + pl > b.len() || dof + sz > b.len() { return None; }
        let path = norm(&b[po..po + pl]);
        let key = (dof, sz);
        let data: Rc<Vec<u8>> = if let Some(rc) = shared.get(&key) {
            rc.clone()
        } else {
            let rc = Rc::new(b[dof..dof + sz].to_vec());
            if sz > 0 { shared.insert(key, rc.clone()); }
            rc
        };
        t.put(&path, kind, mode, data);
    }
    Some(t)
}

/// Pack a Tree into a fresh Vec<u8>.
pub fn pack_tree_vec(tree: &Tree) -> Option<Vec<u8>> {
    let paths: usize = tree.idx.keys().map(|p| p.len()).sum();
    // Unique data bytes only (hardlinked nodes share one Rc buffer).
    let mut uniq: BTreeSet<usize> = BTreeSet::new();
    let mut data = 0usize;
    for &i in tree.idx.values() {
        let nd = &tree.nodes[i];
        if nd.data.is_empty() { continue; }
        if uniq.insert(Rc::as_ptr(&nd.data) as usize) { data += nd.data.len(); }
    }
    let cap = 32 + (tree.idx.len() + 1) * 24 + paths + 64 + data + 4096;
    let mut v = alloc::vec![0u8; cap];
    let n = pack_tree(tree, &mut v);
    if n == 0 { e::console_write(b"[pk] zero\n"); return None; }
    v.truncate(n);
    Some(v)
}

// ---------------------------------------------------------------- pull ------
struct PullResult { image: Option<Vec<u8>>, argv: Vec<Vec<u8>>, env: Vec<Vec<u8>>, workdir: Vec<u8> }

static mut LAST_IMAGE: Option<Vec<u8>> = None;

fn pull_image(ctx0: &NetCtx, host: &[u8], port: u16, repo: &[u8], reference: &[u8]) -> PullResult {
    let mut r = PullResult { image: None, argv: Vec::new(), env: Vec::new(), workdir: b"/".to_vec() };
    let mut ctx = ctx0.clone();
    let mut http = Http::empty();
    if !http.init() { e::console_write(b"[reg] no net eps\n"); return r; }
    // 1) manifest
    let mut p = Vec::new();
    p.extend_from_slice(b"/v2/"); p.extend_from_slice(repo); p.extend_from_slice(b"/manifests/"); p.extend_from_slice(reference);
    let mut man = match http.get(&mut ctx, host, port, &p) { Some(m) => m, None => { e::console_write(b"[reg] manifest fail\n"); return r; } };
    let mj = match parse_json(&man) { Some(v) => v, None => { e::console_write(b"[reg] manifest json fail\n"); return r; } };
    let mut layer_digests: Vec<Vec<u8>> = Vec::new();
    let mut cfg_digest: Vec<u8> = Vec::new();
    if let Some(ms) = mj.get(b"manifests") {
        // index: pick linux/amd64
        let mut pick: Option<Vec<u8>> = None;
        for e in ms.arr().iter() {
            let arch = e.get(b"platform").and_then(|pl| pl.get(b"architecture")).map(|v| v.s().to_vec()).unwrap_or_default();
            let os = e.get(b"platform").and_then(|pl| pl.get(b"os")).map(|v| v.s().to_vec()).unwrap_or_default();
            if arch == b"amd64" && os == b"linux" { pick = Some(e.get(b"digest").map(|v| v.s().to_vec()).unwrap_or_default()); break; }
        }
        let dg = match pick { Some(d) if !d.is_empty() => d, _ => { e::console_write(b"[reg] no amd64 manifest\n"); return r; } };
        let mut p2 = Vec::new();
        p2.extend_from_slice(b"/v2/"); p2.extend_from_slice(repo); p2.extend_from_slice(b"/manifests/"); p2.extend_from_slice(&dg);
        man = match http.get(&mut ctx, host, port, &p2) { Some(m) => m, None => return r };
        match parse_json(&man) { Some(v) => { r_image_fill(&v, &mut layer_digests, &mut cfg_digest); } None => { e::console_write(b"[reg] manifest2 json fail\n"); return r; } }
    } else {
        r_image_fill(&mj, &mut layer_digests, &mut cfg_digest);
    }
    if layer_digests.is_empty() { return r; }
    // 2) config
    if !cfg_digest.is_empty() {
        let mut p3 = Vec::new();
        p3.extend_from_slice(b"/v2/"); p3.extend_from_slice(repo); p3.extend_from_slice(b"/blobs/"); p3.extend_from_slice(&cfg_digest);
        if let Some(cb) = http.get(&mut ctx, host, port, &p3) {
            if !verify_digest(&cb, &cfg_digest) { e::console_write(b"[reg] config digest mismatch\n"); return r; }
            if let Some(cj) = parse_json(&cb) {
                if let Some(c) = cj.get(b"config") {
                    if let Some(ep) = c.get(b"Entrypoint") { for v in ep.arr() { r.argv.push(v.s().to_vec()); } }
                    if let Some(cmd) = c.get(b"Cmd") { for v in cmd.arr() { r.argv.push(v.s().to_vec()); } }
                    if let Some(env) = c.get(b"Env") { for v in env.arr() { r.env.push(v.s().to_vec()); } }
                    if let Some(wd) = c.get(b"WorkingDir") { let w = wd.s(); if !w.is_empty() { r.workdir = w.to_vec(); } }
                }
            }
        }
    }
    if r.argv.is_empty() { r.argv.push(b"/bin/sh".to_vec()); }
    // 3) layers -> tree
    let mut tree = Tree::new();
    for dg in layer_digests.iter() {
        let mut p4 = Vec::new();
        p4.extend_from_slice(b"/v2/"); p4.extend_from_slice(repo); p4.extend_from_slice(b"/blobs/"); p4.extend_from_slice(dg);
        let blob = match http.get(&mut ctx, host, port, &p4) { Some(b) => b, None => { e::console_write(b"[reg] layer fetch fail\n"); return r; } };
        if !verify_digest(&blob, dg) { e::console_write(b"[reg] digest mismatch\n"); return r; }
        e::console_write(b"[reg] layer "); putn(blob.len() as u64); e::console_write(b" digest ok\n");
        let tar = if blob.len() > 2 && blob[0] == 0x1f && blob[1] == 0x8b { match gunzip(&blob) { Some(t) => t, None => { e::console_write(b"[reg] gunzip fail\n"); return r; } } } else { blob };
        apply_tar(&mut tree, &tar);
    }
    // 4) run config files
    let mut cmd = Vec::new();
    for a in r.argv.iter() { cmd.extend_from_slice(a); cmd.push(0); }
    tree.put(b"/etc/cube/cmd", K_FILE, 0o100644, Rc::new(cmd));
    let mut env = Vec::new();
    for ev in r.env.iter() { env.extend_from_slice(ev); env.push(0); }
    tree.put(b"/etc/cube/env", K_FILE, 0o100644, Rc::new(env));
    let mut wd = r.workdir.clone(); wd.push(0);
    tree.put(b"/etc/cube/workdir", K_FILE, 0o100644, Rc::new(wd));
    tree.put(b"/tmp", K_DIR, 0o041777, Rc::new(Vec::new()));
    // 5) pack (hardlink-deduplicated: unique data buffers only)
    match pack_tree_vec(&tree) {
        Some(img) => { r.image = Some(img); }
        None => { e::console_write(b"[reg] pack fail\n"); }
    }
    r
}

fn r_image_fill(mj: &JVal, layers: &mut Vec<Vec<u8>>, cfg: &mut Vec<u8>) {
    if let Some(c) = mj.get(b"config") {
        if let Some(d) = c.get(b"digest") { *cfg = d.s().to_vec(); }
    }
    if let Some(ls) = mj.get(b"layers") {
        for l in ls.arr().iter() {
            if let Some(d) = l.get(b"digest") { layers.push(d.s().to_vec()); }
        }
    }
}

fn parse_hostport(ep: &[u8]) -> Option<(Vec<u8>, u16)> {
    let colon = ep.iter().position(|&c| c == b':')?;
    let host = ep[..colon].to_vec();
    let mut port = 0u16;
    for &c in &ep[colon+1..] { if c.is_ascii_digit() { port = port * 10 + (c - b'0') as u16; } }
    if port == 0 { return None; }
    Some((host, port))
}
fn parse_ip(host: &[u8]) -> Option<u32> {
    let mut ip = 0u32;
    let mut oi = 0; let mut cur = 0u32;
    for &c in host {
        if c == b'.' { ip |= (cur & 0xff) << (8 * oi); oi += 1; cur = 0; }
        else if c.is_ascii_digit() { cur = cur * 10 + (c - b'0') as u32; }
    }
    if oi < 3 { return None; }
    ip |= (cur & 0xff) << (8 * oi);
    Some(ip)
}

// ---- DNS (RFC 1035) over TCP ----
// A minimal A-record resolver: builds a standard query, sends it as a 2-byte
// length-prefixed message over a TCP connection to the resolver, parses the
// answer section (with name compression) for the first A record.
fn dns_query(server: u32, port: u16, name: &[u8]) -> Option<u32> {
    let mut http = Http::empty();
    if !http.init() { return None; }
    let mut spec = [0u8; 40];
    let pre = b"connect:";
    spec[..pre.len()].copy_from_slice(pre);
    let mut sl = pre.len();
    let oct = server.to_le_bytes();
    for i in 0..4 {
        if i > 0 { spec[sl] = b'.'; sl += 1; }
        let mut v = oct[i];
        let mut d = [0u8; 3]; let mut n = 0usize;
        if v == 0 { d[0] = b'0'; n = 1; }
        while v > 0 { d[n] = b'0' + v % 10; n += 1; v /= 10; }
        for k in (0..n).rev() { spec[sl] = d[k]; sl += 1; }
    }
    spec[sl] = b':'; sl += 1;
    let mut pd = [0u8; 6]; let mut pn = 0usize; let mut pv = port;
    while pv > 0 { pd[pn] = b'0' + (pv % 10) as u8; pn += 1; pv /= 10; }
    for k in (0..pn).rev() { spec[sl] = pd[k]; sl += 1; }
    if !e::tcp_open(http.req, http.rep, &spec[..sl]) { e::console_write(b"[reg] dns open fail\n"); return None; }
    let mut tries = 0u64;
    while !e::tcp_connected(http.req, http.rep) {
        e::sleep(2); tries += 1;
        if tries > 1500 { e::tcp_close(http.req, http.rep); return None; }
    }
    // Build query.
    let mut q: Vec<u8> = Vec::new();
    q.extend_from_slice(&[0x12, 0x34, 0x01, 0x00]); // id, RD
    q.extend_from_slice(&[0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00]);
    for label in name.split(|&c| c == b'.') {
        if label.is_empty() { continue; }
        q.push(label.len() as u8);
        q.extend_from_slice(label);
    }
    q.push(0);
    q.extend_from_slice(&[0x00, 0x01, 0x00, 0x01]); // QTYPE A, QCLASS IN
    let mut msg: Vec<u8> = Vec::new();
    msg.extend_from_slice(&(q.len() as u16).to_be_bytes());
    msg.extend_from_slice(&q);
    let mut off = 0usize;
    while off < msg.len() {
        let b = http.buf.as_mut().unwrap();
        let n = core::cmp::min(msg.len() - off, b.len());
        b.as_mut_slice()[..n].copy_from_slice(&msg[off..off + n]);
        let w = e::tcp_write(http.req, http.rep, b, n);
        if w == 0 { e::sleep(1); } else { off += w as usize; }
    }
    // Read 2-byte length + reply.
    let mut resp: Vec<u8> = Vec::new();
    let mut idle = 0u64;
    loop {
        let b = http.buf.as_mut().unwrap();
        let r = e::tcp_read(http.req, http.rep, b, b.len()) as usize;
        if r == 0 {
            idle += 1;
            if resp.len() >= 2 {
                let want = 2 + u16::from_be_bytes([resp[0], resp[1]]) as usize;
                if resp.len() >= want { break; }
            }
            if idle > 2000 { break; }
            e::yield_now();
            continue;
        }
        idle = 0;
        resp.extend_from_slice(&http.buf.as_ref().unwrap().as_slice()[..r]);
    }
    e::tcp_close(http.req, http.rep);
    if resp.len() < 14 { return None; }
    let total = u16::from_be_bytes([resp[0], resp[1]]) as usize;
    let d = &resp[2..2 + core::cmp::min(total, resp.len() - 2)];
    if d.len() < 12 { return None; }
    let ancount = u16::from_be_bytes([d[6], d[7]]) as usize;
    // Skip question section.
    let mut i = 12usize;
    let skip_name = |d: &[u8], mut i: usize| -> Option<usize> {
        loop {
            if i >= d.len() { return None; }
            let l = d[i];
            if l == 0 { return Some(i + 1); }
            if l & 0xc0 == 0xc0 { return Some(i + 2); }
            i += 1 + l as usize;
        }
    };
    let qd = u16::from_be_bytes([d[4], d[5]]) as usize;
    for _ in 0..qd {
        i = skip_name(d, i)?;
        if i + 4 > d.len() { return None; }
        i += 4;
    }
    for _ in 0..ancount {
        i = skip_name(d, i)?;
        if i + 10 > d.len() { return None; }
        let rtype = u16::from_be_bytes([d[i], d[i+1]]);
        let rdlen = u16::from_be_bytes([d[i+8], d[i+9]]) as usize;
        i += 10;
        if i + rdlen > d.len() { return None; }
        if rtype == 1 && rdlen == 4 {
            return Some(u32::from_le_bytes([d[i], d[i+1], d[i+2], d[i+3]]));
        }
        i += rdlen;
    }
    None
}

/// Resolve a pull request. Lines (any order):
///   [https:]host:port          registry endpoint (port 443 implies TLS)
///   repo:tag                   image reference
///   host=<name>                SNI/Host name override when the endpoint is an IP
///   dns=<ip:port>              resolver for host names (RFC 1035 over TCP)
///   proxy=<ip:port>            HTTP CONNECT proxy (TLS through the proxy)
/// Returns (ctx, host, port, repo, reference).
fn parse_pull_req(b: &[u8]) -> Option<(NetCtx, Vec<u8>, u16, Vec<u8>, Vec<u8>)> {
    let ep_line = b.split(|&c| c == 0 || c == b'\n').find(|s| !s.is_empty() && !s.starts_with(b"dns=") && !s.starts_with(b"host=") && !s.starts_with(b"proxy="))?;
    let mut dns: Option<(Vec<u8>, u16)> = None;
    let mut host_override: Option<Vec<u8>> = None;
    let mut proxy_hostport: Option<(Vec<u8>, u16)> = None;
    for l in b.split(|&c| c == 0 || c == b'\n' || c == b' ') {
        if let Some(rest) = l.strip_prefix(b"dns=") { dns = parse_hostport(rest); }
        else if let Some(rest) = l.strip_prefix(b"host=") { host_override = Some(rest.to_vec()); }
        else if let Some(rest) = l.strip_prefix(b"proxy=") { proxy_hostport = parse_hostport(rest); }
    }
    let (ep, explicit_scheme) = if let Some(rest) = ep_line.strip_prefix(b"https://") { (rest, Some(true)) }
        else if let Some(rest) = ep_line.strip_prefix(b"http://") { (rest, Some(false)) }
        else if let Some(rest) = ep_line.strip_prefix(b"https:") { (rest, Some(true)) }
        else if let Some(rest) = ep_line.strip_prefix(b"http:") { (rest, Some(false)) }
        else { (ep_line, None) };
    let (ep_host, ep_port) = parse_hostport(ep)?;
    let (host, port) = match host_override {
        Some(h) => (h, ep_port),
        None => (ep_host, ep_port),
    };
    let https = explicit_scheme.unwrap_or(port == 443);
    let dns_pair = match dns {
        Some((ds, dp)) => match parse_ip(&ds) { Some(ip) => Some((ip, dp)), None => None },
        None => None,
    };
    let proxy = match proxy_hostport {
        Some((ps, pp)) => {
            // proxy must be an IPv4 literal or resolvable via dns=
            let pip = match parse_ip(&ps) {
                Some(ip) => Some(ip),
                None => match dns_pair { Some((d, dp)) => dns_query(d, dp, &ps), None => None },
            };
            match pip { Some(ip) => Some((ip, pp)), None => return None }
        }
        None => None,
    };
    let ctx = NetCtx { https, proxy, dns: dns_pair, token: None };
    // The host must either be an IPv4 literal or resolvable when not using a proxy
    // (with a proxy the CONNECT target is resolved by the proxy).
    let rp = b.split(|&c| c == 0 || c == b'\n').find(|s| !s.is_empty() && s != &ep_line && !s.starts_with(b"dns=") && !s.starts_with(b"host=") && !s.starts_with(b"proxy="))?;
    let (repo, reference) = match rp.iter().rposition(|&c| c == b':') {
        Some(i) => (rp[..i].to_vec(), rp[i+1..].to_vec()),
        None => (rp.to_vec(), b"latest".to_vec()),
    };
    Some((ctx, host, port, repo, reference))
}

/// Handle a registry session request. `out_region` is the server's
/// `cube-out` SharedRegion cap slot (mapped lazily).
pub fn registry_handle(op: u32, data: Option<&[u8]>, out_slot: Option<usize>) -> Result<u64, u32> {
    match op {
        x if x == SOP_PULL_SIZE || x == SOP_PULL => {
            let b = data.ok_or(22u32)?;
            let (ctx, host, port, repo, reference) = parse_pull_req(e::rd_cstr(b, 0)).ok_or(22u32)?;
            // SOP_PULL reuses the bytes downloaded by the preceding SOP_PULL_SIZE
            // (one network pull per session request pair).
            let cached = unsafe { LAST_IMAGE.as_ref().map(|i| i.len()) };
            if op == SOP_PULL && cached.is_some() && cached != Some(0) {
                let img = unsafe { LAST_IMAGE.take().unwrap() };
                let slot = out_slot.ok_or(19u32)?;
                let pages = e::region_pages(slot);
                let mut out = e::slice_at_mut(e::region_map(slot).ok_or(5u32)?, (pages as usize) * 4096);
                if img.len() > out.len() { return Err(28); }
                out[..img.len()].copy_from_slice(&img);
                return Ok(img.len() as u64);
            }
            let res = pull_image(&ctx, &host, port, &repo, &reference);
            let img = res.image.ok_or(5u32)?;
            if op == SOP_PULL_SIZE { let n = img.len() as u64; unsafe { LAST_IMAGE = Some(img); } return Ok(n); }
            let slot = out_slot.ok_or(19u32)?;
            let pages = e::region_pages(slot);
            let mut out = e::slice_at_mut(e::region_map(slot).ok_or(5u32)?, (pages as usize) * 4096);
            if img.len() > out.len() { return Err(28); }
            out[..img.len()].copy_from_slice(&img);
            Ok(img.len() as u64)
        }
        _ => Err(38),
    }
}
