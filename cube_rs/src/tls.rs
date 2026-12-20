// tls.rs — in-guest TLS 1.3/1.2 client (Phase 2b) for the registry session.
//
// Uses rustls (ring crypto provider, no_std unbuffered client API) with the
// Mozilla root store embedded at build time (roots.rs), so certificate chains
// are validated against public CAs (hostname + validity time + signatures).
// Randomness comes from RDRAND (getrandom custom provider in main.rs). The
// guest has no wall clock, so the TimeProvider = embedded build epoch +
// monotonic time since boot (optionally overridden via CUBE_BUILD_UNIX).
//
// Transport: the easyrt netstack TCP terminal. Optional HTTP CONNECT proxy
// (e.g. the cluster proxy when direct egress is blocked) is established in
// plaintext before the TLS handshake.

use alloc::vec::Vec;
use core::sync::atomic::{AtomicUsize, Ordering};
use easyrt as e;

pub struct Resp {
    pub status: u64,
    pub headers: Vec<(Vec<u8>, Vec<u8>)>,
    pub body: Vec<u8>,
}

/// Base Unix time compiled into the image (the guest has no RTC; see module doc).
const DEFAULT_UNIX: u64 = 1797744472;
/// Boot wall clock captured from the startup page at process start (before any
/// SharedRegion mapping can overwrite STARTUP_VA; see `capture_startup_env`).
static mut BOOT_UNIX: u64 = 0;

/// Copy the launcher-injected `CUBE_BOOT_UNIX` env value out of the startup
/// page into a static. Must be called at the very start of `main()`.
pub fn capture_startup_env() {
    let mut val = 0u64;
    for i in 0..e::startup_env_count() {
        let mut tmp = [0u8; 64];
        let n = e::startup_env(i, &mut tmp);
        let v = &tmp[..n];
        if let Some(rest) = v.strip_prefix(b"CUBE_BOOT_UNIX=") {
            let mut b = 0u64;
            let mut ok = false;
            for &c in rest { if c.is_ascii_digit() { b = b.saturating_mul(10).saturating_add((c - b'0') as u64); ok = true; } }
            if ok && b > 1_500_000_000 { val = b; }
        }
    }
    unsafe { BOOT_UNIX = val; }
}

fn unix_now() -> u64 {
    // Prefer the boot-time wall clock injected by the launcher via the startup
    // page env (CUBE_BOOT_UNIX, captured at startup); fall back to the build epoch.
    let mut base = option_env!("CUBE_BUILD_UNIX")
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(DEFAULT_UNIX);
    let booted = unsafe { BOOT_UNIX };
    if booted > 1_500_000_000 { base = booted; }
    base.saturating_add(e::clock_ns() / 1_000_000_000)
}

#[derive(Debug)]
struct GuestTime;
impl rustls::time_provider::TimeProvider for GuestTime {
    fn current_time(&self) -> Option<rustls::pki_types::UnixTime> {
        Some(rustls::pki_types::UnixTime::since_unix_epoch(core::time::Duration::from_secs(unix_now())))
    }
}

fn b64val(c: u8) -> Option<u8> {
    match c {
        b'A'..=b'Z' => Some(c - b'A'),
        b'a'..=b'z' => Some(c - b'a' + 26),
        b'0'..=b'9' => Some(c - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

/// Decode base64 (whitespace ignored) into bytes.
pub fn base64_decode(s: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut acc = 0u32;
    let mut bits = 0u32;
    for &c in s {
        if c == b'=' { break; }
        let Some(v) = b64val(c) else { continue; };
        acc = (acc << 6) | v as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    out
}

/// Parse the embedded root store into DER certificates.
pub fn load_roots(gunzip: fn(&[u8]) -> Option<Vec<u8>>) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    let gz = base64_decode(unsafe { crate::registry::ROOTS_GZ_B64 });
    let Some(blob) = gunzip(&gz) else { return out; };
    let mut i = 0usize;
    while i + 4 <= blob.len() {
        let l = u32::from_le_bytes([blob[i], blob[i+1], blob[i+2], blob[i+3]]) as usize;
        i += 4;
        if i + l > blob.len() { break; }
        out.push(blob[i..i + l].to_vec());
        i += l;
    }
    out
}

fn build_config(roots: &[Vec<u8>]) -> Option<alloc::sync::Arc<rustls::ClientConfig>> {
    let mut store = rustls::RootCertStore::empty();
    let ders: Vec<rustls::pki_types::CertificateDer<'static>> = roots
        .iter()
        .map(|d| rustls::pki_types::CertificateDer::from(d.clone()))
        .collect();
    let (n, _) = store.add_parsable_certificates(ders);
    if n == 0 { return None; }
    let provider = alloc::sync::Arc::new(rustls::crypto::ring::default_provider());
    let cfg = rustls::ClientConfig::builder_with_details(provider, alloc::sync::Arc::new(GuestTime))
        .with_safe_default_protocol_versions().ok()?
        .with_root_certificates(store)
        .with_no_client_auth();
    Some(alloc::sync::Arc::new(cfg))
}

fn write_all_tcp(req: u64, rep: u64, buf: &mut e::SharedBuffer, data: &[u8]) -> bool {
    let mut off = 0usize;
    let mut stalls = 0u32;
    while off < data.len() {
        let n = core::cmp::min(data.len() - off, buf.len());
        buf.as_mut_slice()[..n].copy_from_slice(&data[off..off + n]);
        let w = e::tcp_write(req, rep, buf, n) as usize;
        if w == 0 {
            stalls += 1;
            if stalls > 200000 { return false; }
            e::yield_now();
        } else {
            off += w;
            stalls = 0;
        }
    }
    true
}

fn tcp_connect(req: u64, rep: u64, ip: u32, port: u16) -> bool {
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
    if !e::tcp_open(req, rep, &spec[..sl]) { return false; }
    let mut tries = 0u64;
    while !e::tcp_connected(req, rep) {
        e::sleep(2); tries += 1;
        if tries > 2000 { e::tcp_close(req, rep); return false; }
    }
    true
}

/// Parse a header value (case-insensitive) from a header list.
pub fn header<'a>(headers: &'a [(Vec<u8>, Vec<u8>)], name: &[u8]) -> Option<&'a [u8]> {
    for (k, v) in headers {
        if k.eq_ignore_ascii_case(name) {
            let mut s = v.as_slice();
            while let Some((first, rest)) = s.split_first() {
                if *first == b' ' || *first == b'\t' { s = rest; } else { break; }
            }
            return Some(s);
        }
    }
    None
}

fn find_hdr_end(b: &[u8]) -> Option<usize> {
    let mut i = 0usize;
    while i + 3 < b.len() {
        if b[i] == b'\r' && b[i+1] == b'\n' && b[i+2] == b'\r' && b[i+3] == b'\n' { return Some(i + 4); }
        i += 1;
    }
    None
}

/// Decode chunked transfer-coding.
pub fn dechunk(b: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut i = 0usize;
    loop {
        let mut j = i;
        while j < b.len() && b[j] != b'\r' { j += 1; }
        if j + 2 > b.len() { return None; }
        let line = &b[i..j];
        let mut n = 0usize;
        for &c in line {
            let d = if c.is_ascii_digit() { (c - b'0') as usize }
                else if (b'a'..=b'f').contains(&c) { (c - b'a' + 10) as usize }
                else if (b'A'..=b'F').contains(&c) { (c - b'A' + 10) as usize }
                else { break };
            n = n * 16 + d;
        }
        i = j + 2;
        if n == 0 { break; }
        if i + n > b.len() { return None; }
        out.extend_from_slice(&b[i..i + n]);
        i += n;
        if i + 2 > b.len() || &b[i..i+2] != b"\r\n" { return None; }
        i += 2;
    }
    Some(out)
}

/// Parse an HTTP response head (status + headers) from `head` (without final CRLFCRLF).
fn parse_head(head: &[u8]) -> Option<(u64, Vec<(Vec<u8>, Vec<u8>)>)> {
    let mut lines = head.split(|&c| c == b'\n');
    let status_line = lines.next()?;
    let status_line = status_line.strip_suffix(b"\r").unwrap_or(status_line);
    let mut parts = status_line.split(|&c| c == b' ');
    let _ver = parts.next()?;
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
    Some((status, headers))
}

#[derive(Default)]
struct HeadInfo { cl: Option<usize>, chunked: bool }
impl HeadInfo {
    fn from(headers: &[(Vec<u8>, Vec<u8>)]) -> HeadInfo {
        let mut h = HeadInfo::default();
        if let Some(te) = header(headers, b"transfer-encoding") {
            h.chunked = te.windows(7).any(|w| w.eq_ignore_ascii_case(b"chunked"));
        }
        if let Some(cl) = header(headers, b"content-length") {
            let mut v = 0usize;
            for &c in cl { if c.is_ascii_digit() { v = v * 10 + (c - b'0') as usize; } else { break; } }
            h.cl = Some(v);
        }
        h
    }
    /// Incremental completion check: only inspects the tail for chunked
    /// responses, or compares lengths for Content-Length responses.
    fn complete(&self, plain: &[u8], he: usize) -> Option<usize> {
        let body = &plain[he..];
        if self.chunked {
            // Complete chunked body ends with "0\r\n\r\n".
            if body.len() >= 5 && body.ends_with(b"0\r\n\r\n") { return Some(plain.len()); }
            return None;
        }
        if let Some(cl) = self.cl {
            if body.len() >= cl { return Some(he + cl); }
        }
        None
    }
}

fn response_done(plain: &[u8], eof: bool) -> Option<usize> {
    // Returns Some(total_len_including_headers) if the body looks complete.
    let he = find_hdr_end(plain)?;
    let head = &plain[..he - 4];
    let (_, headers) = parse_head(head)?;
    let body = &plain[he..];
    if let Some(te) = header(&headers, b"transfer-encoding") {
        if te.windows(7).any(|w| w.eq_ignore_ascii_case(b"chunked")) {
            // terminated by 0\r\n\r\n
            let mut i = 0usize;
            loop {
                let mut j = i;
                while j + 1 < body.len() && !(body[j] == b'\r' && body[j+1] == b'\n') { j += 1; }
                if j + 2 > body.len() { break; }
                let mut n = 0usize;
                for &c in &body[i..j] {
                    let d = if c.is_ascii_digit() { (c - b'0') as usize }
                        else if (b'a'..=b'f').contains(&c) { (c - b'a' + 10) as usize }
                        else if (b'A'..=b'F').contains(&c) { (c - b'A' + 10) as usize }
                        else { break };
                    n = n * 16 + d;
                }
                i = j + 2;
                if n == 0 { if i + 2 <= body.len() { return Some(plain.len()); } break; }
                if i + n + 2 > body.len() { break; }
                i += n + 2;
            }
        }
    }
    if let Some(cl) = header(&headers, b"content-length") {
        let mut v = 0usize;
        for &c in cl { if c.is_ascii_digit() { v = v * 10 + (c - b'0') as usize; } else { break; } }
        if body.len() >= v { return Some(he + v); }
    }
    if eof { return Some(plain.len()); }
    None
}

/// Issue one HTTPS request. `ip:port` is the TLS peer unless `proxy` is given
/// (then `ip:port` is the HTTP CONNECT proxy and the CONNECT target is
/// `sni:443`). `host_header` is sent in the Host header.
pub fn https_request(
    ip: u32, port: u16, proxy: Option<(u32, u16)>, sni: &[u8], req: &[u8], max_resp: usize,
) -> Option<Resp> {
    let t0 = e::clock_ns();
    let res = https_request_inner(ip, port, proxy, sni, req, max_resp);
    let dt = (e::clock_ns() - t0) / 1_000_000;
    e::console_write(b"[tls] "); e::console_write(if res.is_some() { b"ok " } else { b"FAIL " }); e::console_write(alloc::format!("{}ms req={} bytes\n", dt, req.len()).as_bytes());
    res
}
fn https_request_inner(
    ip: u32, port: u16, proxy: Option<(u32, u16)>, sni: &[u8], req: &[u8], max_resp: usize,
) -> Option<Resp> {
    let req_ep = e::endpoint_named(b"tcp-req-send")?;
    let rep_ep = e::endpoint_named(b"tcp-rep-recv")?;
    let mut buf = e::SharedBuffer::create(64 * 1024)?;
    let roots = load_roots(crate::registry::gunzip_pub);
    if roots.is_empty() { e::console_write(b"[tls] no roots\n"); return None; }
    let cfg = build_config(&roots)?;
    let name = rustls::pki_types::ServerName::try_from(alloc::string::String::from(core::str::from_utf8(sni).ok()?)).ok()?;

    // 1) TCP connect (direct or via HTTP CONNECT proxy).
    let (t_ip, t_port) = proxy.unwrap_or((ip, port));
    if !tcp_connect(req_ep, rep_ep, t_ip, t_port) {
        e::console_write(b"[tls] tcp connect fail\n");
        return None;
    }
    if proxy.is_some() {
        let mut c = Vec::new();
        c.extend_from_slice(b"CONNECT ");
        c.extend_from_slice(sni);
        c.extend_from_slice(b":443 HTTP/1.1\r\nHost: ");
        c.extend_from_slice(sni);
        c.extend_from_slice(b":443\r\n\r\n");
        if !write_all_tcp(req_ep, rep_ep, &mut buf, &c) { e::tcp_close(req_ep, rep_ep); return None; }
        let mut hdr: Vec<u8> = Vec::new();
        let mut idle = 0u64;
        while find_hdr_end(&hdr).is_none() {
            let r = e::tcp_read(req_ep, rep_ep, &buf, buf.len()) as usize;
            if r == 0 {
                idle += 1;
                if idle > 400000 { e::tcp_close(req_ep, rep_ep); return None; }
                e::yield_now();
                continue;
            }
            idle = 0;
            if hdr.len() > 8192 { e::tcp_close(req_ep, rep_ep); return None; }
            hdr.extend_from_slice(&buf.as_slice()[..r]);
        }
        let he = find_hdr_end(&hdr)?;
        if !hdr[..he].starts_with(b"HTTP/1.1 200") && !hdr[..he].starts_with(b"HTTP/1.0 200") {
            e::console_write(b"[tls] connect proxy refused\n");
            e::tcp_close(req_ep, rep_ep);
            return None;
        }
    }

    let mut conn = match rustls::client::UnbufferedClientConnection::new(cfg, name) {
        Ok(c) => c, Err(_) => { e::tcp_close(req_ep, rep_ep); return None; }
    };
    let mut inbuf: Vec<u8> = Vec::new();
    let mut plain: Vec<u8> = Vec::new();
    let mut pending: Vec<u8> = req.to_vec();
    let mut eof = false;
    let mut idle = 0u64;

    let mut iterations = 0u64;
    let mut hdr_end: Option<usize> = None;
    let mut head_parsed = false;
    let mut hdr_info = HeadInfo::default();
    loop {
        iterations += 1;

        if iterations > 20_000_000 { break; }
        let mut need_read = false;
        let mut got_plain = false;
        let mut closed = false;
        let mut out: Vec<u8> = Vec::new();
        let mut buf_in = core::mem::take(&mut inbuf);
        let mut discard = 0usize;
        {

            let st = conn.process_tls_records(&mut buf_in);
            discard = st.discard;
            match st.state {
                Ok(rustls::unbuffered::ConnectionState::EncodeTlsData(mut enc)) => {
                    let mut ob = alloc::vec![0u8; 32 * 1024];
                    if let Ok(n) = enc.encode(&mut ob) { out.extend_from_slice(&ob[..n]); }
                    else { e::console_write(b"[tls] encode fail\n"); closed = true; }
                }
                Ok(rustls::unbuffered::ConnectionState::TransmitTlsData(t)) => { t.done(); }
                Ok(rustls::unbuffered::ConnectionState::WriteTraffic(mut wt)) => {
                    if !pending.is_empty() {
                        let n = core::cmp::min(pending.len(), 16384);
                        let mut ob = alloc::vec![0u8; 24 * 1024];
                        match wt.encrypt(&pending[..n], &mut ob) {
                            Ok(m) => { out.extend_from_slice(&ob[..m]); pending.drain(..n); }
                            Err(_) => { e::console_write(b"[tls] encrypt fail\n"); closed = true; }
                        }
                    } else {
                        need_read = true;
                    }
                }
                Ok(rustls::unbuffered::ConnectionState::ReadTraffic(mut rt)) => {
                    while let Some(rec) = rt.next_record() {
                        match rec {
                            Ok(r) => { plain.extend_from_slice(r.payload); got_plain = true; }
                            Err(_) => { e::console_write(b"[tls] record err\n"); closed = true; break; }
                        }
                    }
                    // After draining the available plaintext we always need more
                    // TLS records from the peer unless the response is complete.
                    need_read = true;
                }
                Ok(rustls::unbuffered::ConnectionState::PeerClosed) => { closed = true; }
                Ok(rustls::unbuffered::ConnectionState::Closed) => { closed = true; }
                Ok(rustls::unbuffered::ConnectionState::BlockedHandshake) => { need_read = true; }
                Ok(_) => { need_read = true; }
                Err(err) => {
                    let _ = err;
                    closed = true;
                }
            }
        }
        if discard > 0 { let d = core::cmp::min(discard, buf_in.len()); buf_in.drain(..d); }
        inbuf = buf_in;
        if !out.is_empty() {
            if !write_all_tcp(req_ep, rep_ep, &mut buf, &out) { closed = true; }
        }
        if closed { eof = true; break; }
        if got_plain {
            if hdr_end.is_none() { hdr_end = find_hdr_end(&plain); }
            if let Some(he) = hdr_end {
                if !head_parsed {
                    if let Some((_, headers)) = parse_head(&plain[..he - 4]) {
                        hdr_info = HeadInfo::from(&headers);
                        head_parsed = true;
                    }
                }
                if head_parsed {
                    if let Some(done) = hdr_info.complete(&plain, he) { let _ = done; break; }
                }
            }
            if plain.len() > max_resp { break; }
        }
        got_plain = false;
        if need_read {
            let r = e::tcp_read(req_ep, rep_ep, &buf, buf.len()) as usize;
            if r == 0 {
                idle += 1;
                if idle > 400000 { break; }
                e::yield_now();
            } else {
                idle = 0;
                if inbuf.len() + r > (4 << 20) { break; }
                inbuf.extend_from_slice(&buf.as_slice()[..r]);
            }
        }
    }
    e::tcp_close(req_ep, rep_ep);
    let he = find_hdr_end(&plain)?;
    let (status, headers) = parse_head(&plain[..he - 4])?;
    let mut body = plain[he..].to_vec();
    if let Some(te) = header(&headers, b"transfer-encoding") {
        if te.windows(7).any(|w| w.eq_ignore_ascii_case(b"chunked")) {
            if let Some(d) = dechunk(&body) { body = d; }
        } else if let Some(cl) = header(&headers, b"content-length") {
            let mut v = 0usize;
            for &c in cl { if c.is_ascii_digit() { v = v * 10 + (c - b'0') as usize; } else { break; } }
            if body.len() > v { body.truncate(v); }
        }
    } else if let Some(cl) = header(&headers, b"content-length") {
        let mut v = 0usize;
        for &c in cl { if c.is_ascii_digit() { v = v * 10 + (c - b'0') as usize; } else { break; } }
        if body.len() > v { body.truncate(v); }
    }
    let _ = eof;
    Some(Resp { status, headers, body })
}

/// ring's C sources are built with stack-protector; the guest has no libc, so
/// provide the canary check (fail-stop: spin forever).
#[no_mangle]
pub extern "C" fn __stack_chk_fail() -> ! {
    e::console_write(b"[tls] stack check fail\n");
    loop { e::yield_now(); }
}

/// RDRAND-based entropy for the custom getrandom provider.
/// Request `dest.len()` bytes from the ring-3 virtio-rng service (`rngd`) via
/// the named endpoints granted by init. Returns true on success.
fn rngd_fill(dest: &mut [u8]) -> bool {
    let req_ep = match e::endpoint_named(b"rng-req-send") { Some(v) => v, None => return false };
    let rep_ep = match e::endpoint_named(b"rng-rep-recv") { Some(v) => v, None => return false };
    let n = core::cmp::min(dest.len(), 4096);
    if n == 0 { return true; }
    let mut buf = match e::SharedBuffer::create(n) { Some(b) => b, None => return false };
    let mut off = 0usize;
    while off < dest.len() {
        let n = core::cmp::min(dest.len() - off, n);
        e::send_cap(req_ep, n as u64, buf.cap_slot());
        let got = e::recv(rep_ep) as usize;
        if got == 0 || got > n { return false; }
        dest[off..off + got].copy_from_slice(&buf.as_slice()[..got]);
        off += got;
    }
    true
}

pub fn fill_random(dest: &mut [u8]) -> Result<(), getrandom::Error> {
    static mut RNG_SRC: u8 = 0;
    if rngd_fill(dest) {
        unsafe { if RNG_SRC == 0 { RNG_SRC = 1; e::console_write(b"[tls] rng: virtio-rng\n"); } }
        return Ok(());
    }
    unsafe { if RNG_SRC == 0 { RNG_SRC = 2; e::console_write(b"[tls] rng: rdrand fallback\n"); } }
    let mut i = 0usize;
    while i < dest.len() {
        let val: u64;
        #[cfg(target_arch = "x86_64")]
        unsafe {
            let mut ok: u8;
            let mut v: u64 = 0;
            let mut tries = 0u32;
            loop {
                let mut good: u8;
                core::arch::asm!("rdrand {v}", "setc {good}", v = out(reg) v, good = out(reg_byte) good, options(nostack));
                if good != 0 { break; }
                tries += 1;
                if tries > 64 {
                    v = e::clock_ns().wrapping_mul(0x9e3779b97f4a7c15) | 1;
                    break;
                }

            }
            val = v;
        }
        #[cfg(not(target_arch = "x86_64"))]
        { val = e::clock_ns().wrapping_mul(0x9e3779b97f4a7c15); }
        let bytes = val.to_le_bytes();
        let n = core::cmp::min(8, dest.len() - i);
        dest[i..i + n].copy_from_slice(&bytes[..n]);
        i += n;
    }
    let _ = AtomicUsize::new(0).load(Ordering::Relaxed);
    Ok(())
}
