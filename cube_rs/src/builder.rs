// builder.rs — Phase 3 Dockerfile/Containerfile builder (ring 3).
//
// Included from main.rs. The builder works on an image Tree (registry.rs):
//
//   SOP_BUILD 0x120: the caller supplies a SharedBuffer containing
//     - a base CUBEIMG1 image (or 0 bytes + `FROM scratch`),
//     - the Dockerfile text,
//   plus (in the session):
//     - `cube-out`   SharedRegion: the built image is written here,
//     - `cube-upper` SharedRegion: the writable overlay for one RUN step
//       (the builder grants it to the temporary container's linuxserver, which
//       dumps its upper layer into it on exit; the builder merges it into the
//       tree).
//
// Supported directives: FROM, RUN, COPY, ADD, ENV, WORKDIR, CMD, ENTRYPOINT,
// ARG, LABEL, EXPOSE, USER, SHELL, VOLUME, plus comments/blank lines and
// backslash line continuations. RUN executes `/bin/sh -c <cmd>` in a temporary
// container (imagefs_rs + linuxserver) and commits the overlay.
//
// Request buffer layout (first word inside the SharedBuffer):
//   [u32 img_len][img bytes pad8][dockerfile bytes...]

use alloc::vec::Vec;
use easyrt as e;
use alloc::rc::Rc;

use crate::registry::{self, Tree, K_FILE, K_DIR};

const SOP_BUILD: u32 = 0x120;

fn console(s: &[u8]) { e::console_write(s); }
fn putn2(mut v: u64) {
    let mut b = [0u8; 20]; let mut n = 0usize;
    if v == 0 { b[0] = b'0'; n = 1; }
    while v > 0 { b[n] = b'0' + (v % 10) as u8; n += 1; v /= 10; }
    for i in 0..n { e::console_put(b[n - 1 - i]); }
}

/// Split Dockerfile text into logical instructions (joins `\` continuations,
/// drops comments/blank lines).
fn instructions(text: &[u8]) -> Vec<Vec<u8>> {
    let mut out: Vec<Vec<u8>> = Vec::new();
    let mut cur: Vec<u8> = Vec::new();
    for line in text.split(|&c| c == b'\n') {
        let mut l = line.to_vec();
        if l.last() == Some(&b'\r') { l.pop(); }
        if cur.is_empty() {
            let t = l.iter().position(|&c| c != b' ' && c != b'\t').unwrap_or(l.len());
            if t >= l.len() || l[t] == b'#' { continue; }
            cur = l[t..].to_vec();
        } else {
            cur.extend_from_slice(&l);
        }
        let trimmed_right = { let mut k = cur.len(); while k > 0 && (cur[k-1] == b' ' || cur[k-1] == b'\t') { k -= 1; } k };
        if trimmed_right == 0 { cur.clear(); continue; }
        if cur[trimmed_right - 1] == b'\\' {
            cur.truncate(trimmed_right - 1);
            continue;
        }
        out.push(core::mem::take(&mut cur));
    }
    if cur.iter().any(|&c| c != b' ' && c != b'\t') { out.push(cur); }
    out
}

/// Split an instruction into keyword (uppercased) and argument bytes.
fn split_kw(instr: &[u8]) -> (Vec<u8>, Vec<u8>) {
    let mut i = 0usize;
    while i < instr.len() && instr[i] != b' ' && instr[i] != b'\t' { i += 1; }
    let kw = instr[..i].to_ascii_uppercase();
    let mut a = i;
    while a < instr.len() && (instr[a] == b' ' || instr[a] == b'\t') { a += 1; }
    (kw, instr[a..].to_vec())
}

/// Split words honoring single/double quotes and backslash escapes; returns
/// (word, had_quote) pairs so we know whether a word was quoted.
fn split_words(a: &[u8]) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    let mut cur: Vec<u8> = Vec::new();
    let mut in_s = false; let mut in_d = false;
    let mut have = false;
    let mut i = 0usize;
    while i < a.len() {
        let c = a[i];
        if in_s { if c == b'\'' { in_s = false; } else { cur.push(c); } have = true; i += 1; continue; }
        if in_d { if c == b'"' { in_d = false; } else { cur.push(c); } have = true; i += 1; continue; }
        match c {
            b'\'' => { in_s = true; have = true; }
            b'"' => { in_d = true; have = true; }
            b' ' | b'\t' => { if have { out.push(core::mem::take(&mut cur)); have = false; } }
            b'\\' if i + 1 < a.len() => { i += 1; cur.push(a[i]); have = true; }
            _ => { cur.push(c); have = true; }
        }
        i += 1;
    }
    if have { out.push(cur); }
    out
}

/// Split an exec-form JSON array (`["a", "b c", "d"]`) into words.
fn json_array_words(a: &[u8]) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    let mut cur: Vec<u8> = Vec::new();
    let mut in_s = false; let mut have = false;
    let mut i = 0usize;
    while i < a.len() {
        let c = a[i];
        if in_s {
            if c == b'"' { in_s = false; }
            else if c == b'\\' && i + 1 < a.len() { i += 1; cur.push(a[i]); }
            else { cur.push(c); }
            have = true;
        } else {
            match c {
                b'"' => { in_s = true; have = true; }
                b',' => { if have { out.push(core::mem::take(&mut cur)); have = false; } }
                b' ' | b'\t' => {}
                _ => { cur.push(c); have = true; }
            }
        }
        i += 1;
    }
    if have { out.push(cur); }
    out
}

fn find_sub(h: &[u8], n: &[u8]) -> Option<usize> {
    if n.is_empty() || h.len() < n.len() { return None; }
    for i in 0..=(h.len()-n.len()) { if &h[i..i+n.len()] == n { return Some(i); } }
    None
}

/// JSON-string-escape a byte string (for writing OCI config.json).
fn jstr(s: &[u8]) -> Vec<u8> {
    let mut o = alloc::vec![b'"'];
    for &c in s {
        match c {
            b'"' => { o.extend_from_slice(b"\\\""); }
            b'\\' => { o.extend_from_slice(b"\\\\"); }
            b'\n' => { o.extend_from_slice(b"\\n"); }
            b'\r' => { o.extend_from_slice(b"\\r"); }
            b'\t' => { o.extend_from_slice(b"\\t"); }
            c if c < 0x20 => { o.extend_from_slice(b"\\u00"); let h = b"0123456789abcdef"; o.push(h[(c >> 4) as usize]); o.push(h[(c & 15) as usize]); }
            c => o.push(c),
        }
    }
    o.push(b'"');
    o
}

struct Svc {
    name: Vec<u8>,
    exec: Vec<Vec<u8>>,
    persist: bool,
    user: Vec<u8>,
    env: Vec<Vec<u8>>,
    workdir: Vec<u8>,
    provides: Vec<Vec<u8>>,
    wants: Vec<Vec<u8>>,
    ifaces: Vec<Vec<u8>>,
    publish: Vec<Vec<u8>>,
    restart: Vec<u8>,
    healthcheck: Vec<u8>,
    quota: Vec<u8>,
}

struct BuildCfg {
    entrypoint: Vec<Vec<u8>>,
    cmd: Vec<Vec<u8>>,
    env: Vec<Vec<u8>>,
    workdir: Vec<u8>,
    user: Vec<u8>,
    expose: Vec<Vec<u8>>,
    labels: Vec<(Vec<u8>, Vec<u8>)>,
    shell: Vec<Vec<u8>>,
    args: Vec<(Vec<u8>, Vec<u8>)>,
    // zonefile (superset of Containerfile) fields
    os: Vec<u8>,
    runtime: Vec<u8>,
    arch: Vec<u8>,
    quota: Vec<u8>,
    display: Vec<u8>,
    init: Vec<u8>,
    kernel: Vec<u8>,
    kernel_args: Vec<u8>,
    initrd: Vec<u8>,
    disk: Vec<u8>,
    devices: Vec<Vec<u8>>,
    services: Vec<Svc>,
}

impl BuildCfg {
    fn new() -> BuildCfg {
        BuildCfg { entrypoint: Vec::new(), cmd: Vec::new(), env: Vec::new(), workdir: b"/".to_vec(),
                   user: Vec::new(), expose: Vec::new(), labels: Vec::new(),
                   shell: alloc::vec![b"/bin/sh".to_vec(), b"-c".to_vec()], args: Vec::new(),
                   os: Vec::new(), runtime: Vec::new(), arch: b"amd64".to_vec(), quota: Vec::new(), display: Vec::new(),
                   init: Vec::new(), kernel: Vec::new(), kernel_args: Vec::new(), initrd: Vec::new(),
                   disk: Vec::new(), devices: Vec::new(), services: Vec::new() }
    }
    fn expand_args(&self, s: &[u8]) -> Vec<u8> {
        // Replace $NAME and ${NAME} with ARG/ENV values (ENV wins).
        let mut out = Vec::new();
        let mut i = 0usize;
        while i < s.len() {
            if s[i] == b'$' && i + 1 < s.len() {
                let (name, adv) = if s[i+1] == b'{' {
                    let mut j = i + 2; while j < s.len() && s[j] != b'}' { j += 1; }
                    (s[i+2..j].to_vec(), (j + 1).min(s.len()) - i)
                } else {
                    let mut j = i + 1; while j < s.len() && (s[j].is_ascii_alphanumeric() || s[j] == b'_') { j += 1; }
                    (s[i+1..j].to_vec(), j - i)
                };
                let mut val: Option<Vec<u8>> = None;
                for e in self.env.iter() {
                    if let Some(p) = e.iter().position(|&c| c == b'=') { if &e[..p] == &name[..] { val = Some(e[p+1..].to_vec()); } }
                }
                if val.is_none() {
                    for (k, v) in self.args.iter() { if k == &name { val = Some(v.clone()); } }
                }
                if let Some(v) = val { out.extend_from_slice(&v); } else { out.extend_from_slice(&s[i..i+adv]); }
                i += adv;
            } else { out.push(s[i]); i += 1; }
        }
        out
    }
    fn write_run_config(&self, tree: &mut Tree) {
        let mut cmd = Vec::new();
        for a in self.entrypoint.iter().chain(self.cmd.iter()) { cmd.extend_from_slice(a); cmd.push(0); }
        if cmd.is_empty() { cmd.extend_from_slice(b"/bin/sh\0"); }
        tree.put(b"/etc/cube/cmd", K_FILE, 0o100644, Rc::new(cmd));
        let mut env = Vec::new();
        for e in self.env.iter() { env.extend_from_slice(e); env.push(0); }
        tree.put(b"/etc/cube/env", K_FILE, 0o100644, Rc::new(env));
        let mut wd = self.workdir.clone(); wd.push(0);
        tree.put(b"/etc/cube/workdir", K_FILE, 0o100644, Rc::new(wd));
        // OCI config.json for downstream tools.
        let mut c = Vec::new();
        c.extend_from_slice(b"{\"architecture\":\"amd64\",\"os\":\"linux\",\"config\":{");
        c.extend_from_slice(b"\"Entrypoint\":[");
        for (i, a) in self.entrypoint.iter().enumerate() { if i > 0 { c.push(b','); } c.extend_from_slice(&jstr(a)); }
        c.extend_from_slice(b"],\"Cmd\":[");
        for (i, a) in self.cmd.iter().enumerate() { if i > 0 { c.push(b','); } c.extend_from_slice(&jstr(a)); }
        c.extend_from_slice(b"],\"Env\":[");
        for (i, a) in self.env.iter().enumerate() { if i > 0 { c.push(b','); } c.extend_from_slice(&jstr(a)); }
        c.extend_from_slice(b"],\"WorkingDir\":"); c.extend_from_slice(&jstr(&self.workdir));
        c.extend_from_slice(b",\"User\":"); c.extend_from_slice(&jstr(&self.user));
        c.extend_from_slice(b",\"ExposedPorts\":{");
        for (i, p) in self.expose.iter().enumerate() {
            if i > 0 { c.push(b','); }
            c.extend_from_slice(&jstr(&{ let mut k = p.clone(); k.push(b'/'); k.extend_from_slice(b"tcp"); k }));
            c.extend_from_slice(b":{}");
        }
        c.extend_from_slice(b"},\"Labels\":{");
        for (i, (k, v)) in self.labels.iter().enumerate() {
            if i > 0 { c.push(b','); }
            c.extend_from_slice(&jstr(k)); c.push(b':'); c.extend_from_slice(&jstr(v));
        }
        c.extend_from_slice(b"}}}");
        tree.put(b"/etc/cube/config.json", K_FILE, 0o100644, Rc::new(c));
        // Zone descriptor (zonefile / zone layer): /etc/easy/zone.json
        let os = if self.os.is_empty() { b"linux".to_vec() } else { self.os.clone() };
        let runtime = if !self.runtime.is_empty() { self.runtime.clone() }
            else if os == b"easyos" { b"native".to_vec() }
            else if os == b"linux" { b"linux".to_vec() }
            else if !self.kernel.is_empty() || !self.initrd.is_empty() || !self.disk.is_empty() { b"vm".to_vec() }
            else { b"linux".to_vec() };
        let mut z = Vec::new();
        z.extend_from_slice(b"{\"zonefile\":\"0.1\",\"os\":"); z.extend_from_slice(&jstr(&os));
        z.extend_from_slice(b",\"runtime\":"); z.extend_from_slice(&jstr(&runtime));
        z.extend_from_slice(b",\"arch\":"); z.extend_from_slice(&jstr(&self.arch));
        if !self.init.is_empty() { z.extend_from_slice(b",\"init\":"); z.extend_from_slice(&jstr(&self.init)); }
        if !self.quota.is_empty() { z.extend_from_slice(b",\"quota\":"); z.extend_from_slice(&jstr(&self.quota)); }
        if !self.display.is_empty() { z.extend_from_slice(b",\"display\":"); z.extend_from_slice(&jstr(&self.display)); }
        if !self.kernel.is_empty() { z.extend_from_slice(b",\"kernel\":"); z.extend_from_slice(&jstr(&self.kernel)); }
        if !self.kernel_args.is_empty() { z.extend_from_slice(b",\"kernel_args\":"); z.extend_from_slice(&jstr(&self.kernel_args)); }
        if !self.initrd.is_empty() { z.extend_from_slice(b",\"initrd\":"); z.extend_from_slice(&jstr(&self.initrd)); }
        if !self.disk.is_empty() { z.extend_from_slice(b",\"disk\":"); z.extend_from_slice(&jstr(&self.disk)); }
        if !self.devices.is_empty() {
            z.extend_from_slice(b",\"devices\":[");
            for (i, d) in self.devices.iter().enumerate() { if i > 0 { z.push(b','); } z.extend_from_slice(&jstr(d)); }
            z.push(b']');
        }
        z.extend_from_slice(b",\"services\":[");
        for (i, sv) in self.services.iter().enumerate() {
            if i > 0 { z.push(b','); }
            z.extend_from_slice(b"{\"name\":"); z.extend_from_slice(&jstr(&sv.name));
            z.extend_from_slice(b",\"exec\":[");
            for (k, a) in sv.exec.iter().enumerate() { if k > 0 { z.push(b','); } z.extend_from_slice(&jstr(a)); }
            z.push(b']');
            z.extend_from_slice(b",\"persist\":"); z.extend_from_slice(if sv.persist { b"true" } else { b"false" });
            if !sv.user.is_empty() { z.extend_from_slice(b",\"user\":"); z.extend_from_slice(&jstr(&sv.user)); }
            if !sv.env.is_empty() {
                z.extend_from_slice(b",\"env\":[");
                for (k, e) in sv.env.iter().enumerate() { if k > 0 { z.push(b','); } z.extend_from_slice(&jstr(e)); }
                z.push(b']');
            }
            if !sv.workdir.is_empty() { z.extend_from_slice(b",\"workdir\":"); z.extend_from_slice(&jstr(&sv.workdir)); }
            if !sv.provides.is_empty() {
                z.extend_from_slice(b",\"provides\":[");
                for (k, e) in sv.provides.iter().enumerate() { if k > 0 { z.push(b','); } z.extend_from_slice(&jstr(e)); }
                z.push(b']');
            }
            if !sv.wants.is_empty() {
                z.extend_from_slice(b",\"wants\":[");
                for (k, e) in sv.wants.iter().enumerate() { if k > 0 { z.push(b','); } z.extend_from_slice(&jstr(e)); }
                z.push(b']');
            }
            if !sv.ifaces.is_empty() {
                z.extend_from_slice(b",\"ifaces\":[");
                for (k, e) in sv.ifaces.iter().enumerate() { if k > 0 { z.push(b','); } z.extend_from_slice(&jstr(e)); }
                z.push(b']');
            }
            if !sv.publish.is_empty() {
                z.extend_from_slice(b",\"publish\":[");
                for (k, e) in sv.publish.iter().enumerate() { if k > 0 { z.push(b','); } z.extend_from_slice(&jstr(e)); }
                z.push(b']');
            }
            if !sv.restart.is_empty() { z.extend_from_slice(b",\"restart\":"); z.extend_from_slice(&jstr(&sv.restart)); }
            if !sv.healthcheck.is_empty() { z.extend_from_slice(b",\"healthcheck\":"); z.extend_from_slice(&jstr(&sv.healthcheck)); }
            if !sv.quota.is_empty() { z.extend_from_slice(b",\"quota\":"); z.extend_from_slice(&jstr(&sv.quota)); }
            z.push(b'}');
        }
        z.extend_from_slice(b"]}\n");
        tree.put(b"/etc/easy/zone.json", K_FILE, 0o100644, Rc::new(z));
    }
}

/// Merge a CUBELAYER1 dump (from linuxserver's upper overlay) into the tree.
fn merge_upper(tree: &mut Tree, dump: &[u8]) -> usize {
    if dump.len() < 14 || &dump[0..10] != b"CUBELAYER1" { return 0; }
    let n = u32::from_le_bytes([dump[10], dump[11], dump[12], dump[13]]) as usize;
    let mut o = 14usize;
    let mut merged = 0usize;
    for _ in 0..n {
        if o + 2 > dump.len() { break; }
        let pl = u16::from_le_bytes([dump[o], dump[o+1]]) as usize; o += 2;
        if o + pl + 1 + 4 + 4 > dump.len() { break; }
        let path = dump[o..o+pl].to_vec(); o += pl;
        let kind = dump[o]; o += 1;
        let mode = u32::from_le_bytes([dump[o], dump[o+1], dump[o+2], dump[o+3]]); o += 4;
        let dl = u32::from_le_bytes([dump[o], dump[o+1], dump[o+2], dump[o+3]]) as usize; o += 4;
        if o + dl > dump.len() { break; }
        let data = Rc::new(dump[o..o+dl].to_vec()); o += dl;
        tree.put(&path, kind, mode, data);
        merged += 1;
    }
    merged
}

/// Resolve a path against the builder WORKDIR inside the tree.
fn resolve_in_tree(cfg: &BuildCfg, p: &[u8]) -> Vec<u8> {
    if !p.is_empty() && p[0] == b'/' { return registry::norm(p); }
    let mut base = cfg.workdir.clone();
    if base.is_empty() { base = b"/".to_vec(); }
    if base.last() != Some(&b'/') { base.push(b'/'); }
    base.extend_from_slice(p);
    registry::norm(&base)
}

/// Copy a file/dir from the build context tree (a second Tree supplied by the
/// caller in the request buffer? Phase 3: context is a CUBEIMG1 too).
fn copy_from_context(dst: &mut Tree, ctx: &Tree, src: &[u8], target: &[u8]) -> usize {
    let src = registry::norm(src);
    let target = registry::norm(target);
    let mut n = 0usize;
    // Exact file match.
    if let Some(&i) = ctx.idx.get(&src) {
        let nd = &ctx.nodes[i];
        if nd.kind != K_DIR {
            // If target is an existing dir or ends with '/', place inside it.
            let td = dst.idx.get(&target).map(|&i| dst.nodes[i].kind == K_DIR).unwrap_or(false);
            let dest = if td || target.last() == Some(&b'/') {
                let base = nd.path.rsplit(|&c| c == b'/').next().unwrap_or(&nd.path);
                let mut p = target.clone(); if p.last() != Some(&b'/') { p.push(b'/'); } p.extend_from_slice(base); registry::norm(&p)
            } else { target.clone() };
            dst.put(&dest, nd.kind, nd.mode, nd.data.clone());
            return 1;
        }
    }
    // Directory (or file under the source prefix): copy recursively.
    let pfx = if src == b"/" { b"/".to_vec() } else { let mut p = src.clone(); p.push(b'/'); p };
    for (p, &i) in ctx.idx.iter() {
        if p == &src || p.starts_with(&pfx) {
            let rel = &p[src.len().min(p.len())..];
            let rel = if rel.starts_with(b"/") { &rel[1..] } else { rel };
            let mut dest = target.clone();
            if dest.last() != Some(&b'/') { dest.push(b'/'); }
            dest.extend_from_slice(rel);
            let dest = registry::norm(&dest);
            let nd = &ctx.nodes[i];
            dst.put(&dest, nd.kind, nd.mode, nd.data.clone());
            n += 1;
        }
    }
    n
}

/// Run one RUN command in a temporary container (imagefs_rs + linuxserver) on
/// a snapshot of `tree`, then merge the container's upper overlay back into
/// `tree`. The upper dump region is `upper_slot` (SharedRegion).
fn run_step(tree: &mut Tree, cmd: &[u8], upper_slot: usize) -> bool {
    // Snapshot the current tree as CUBEIMG1 into a SharedRegion for imagefs.
    let img = match registry::pack_tree_vec(tree) { Some(i) => i, None => { console(b"[builder] pack fail\n"); return false; } };
    let pages = ((img.len() + 4095) / 4096) as u64;
    let rgn = match e::region_create_scatter(pages) { Some(r) => r, None => { console(b"[builder] rgn fail\n"); return false; } };
    let va = match e::region_map(rgn) { Some(v) => v, None => { console(b"[builder] rmap fail\n"); return false; } };
    unsafe { core::ptr::copy_nonoverlapping(img.as_ptr(), va as *mut u8, img.len()); }
    let fs_open = match e::create_endpoint(e::CAP_SEND | e::CAP_RECV | e::CAP_GRANT) { Some(s) => s, None => return false };
    let fpid = match e::spawn_suspended(crate::IMAGEFS_ELF) { Some(p) => p, None => { console(b"[builder] spawn fs fail\n"); return false; } };
    let _ = e::cap_copy_named(rgn, fpid as usize, e::CAP_READ | e::CAP_WRITE, b"cube-image");
    let _ = e::cap_copy_named(fs_open, fpid as usize, e::CAP_SEND | e::CAP_RECV | e::CAP_GRANT, b"fs-open");
    if let Some(sp) = e::build_startup_page(&[b"imagefs"], &[], &[]) { let _ = e::map_into(fpid as usize, sp, e::STARTUP_VA); }
    if !e::start_task(fpid) { return false; }
    let lpid = match e::spawn_suspended(crate::LINUXSERVER_ELF) { Some(p) => p, None => { console(b"[builder] spawn lsrv fail\n"); return false; } };
    let _ = e::cap_copy_named(fs_open, lpid as usize, e::CAP_SEND, b"fs-open-send");
    let _ = e::cap_copy_named(upper_slot, lpid as usize, e::CAP_READ | e::CAP_WRITE, b"cube-upper");
    let args: [&[u8]; 3] = [b"/bin/sh", b"-c", cmd];
    if let Some(sp) = e::build_startup_page(&args, &[], &[]) { let _ = e::map_into(lpid as usize, sp, e::STARTUP_VA); }
    if !e::start_task(lpid) { return false; }
    let code = e::wait(lpid);
    let _ = e::task_kill(fpid);
    // Merge the upper dump (written by linuxserver at exit) into the tree.
    let upages = e::region_pages(upper_slot);
    if let Some(uva) = e::region_map(upper_slot) {
        let dump = unsafe { core::slice::from_raw_parts(uva as *const u8, (upages as usize) * 4096) };
        let n = merge_upper(tree, dump);
        console(b"[builder] RUN merged "); putn2(n as u64); console(b" upper entries, exit="); putn2(code as u64); console(b"\n");
    }
    code == 0
}

/// Execute a build. Returns the built image bytes or None.
pub fn build(base_img: &[u8], dockerfile: &[u8], upper_slot: usize) -> Option<Vec<u8>> {
    let mut tree = if base_img.is_empty() { Tree::new() } else { registry::parse_cubeimg(base_img)? };
    let mut cfg = BuildCfg::new();
    // Base image run config, if present.
    if let Some(&i) = tree.idx.get(b"/etc/cube/workdir".as_slice()) {
        let d: Vec<u8> = tree.nodes[i].data.iter().take_while(|&&c| c != 0 && c != b'\n').cloned().collect();
        if !d.is_empty() { cfg.workdir = d; }
    }
    let mut cur_svc: Option<usize> = None;
    for instr in instructions(dockerfile).iter() {
        let (kw, arg) = split_kw(instr);
        // SERVICE block member directives (only while inside a SERVICE block and
        // the keyword is one of the block keywords).
        if let Some(si) = cur_svc {
            let ws = split_words(&arg);
            let one = ws.first().cloned().unwrap_or_default();
            let in_block = match kw.as_slice() {
                b"EXEC" | b"PERSIST" | b"PROVIDES" | b"WANTS" | b"IFACE" | b"PUBLISH" | b"RESTART" | b"HEALTHCHECK" => true,
                b"USER" | b"ENV" | b"WORKDIR" | b"QUOTA" => true,
                _ => false,
            };
            if in_block {
                match kw.as_slice() {
                    b"EXEC" => {
                        let all = cfg.expand_args(&arg);
                        if all.first() == Some(&b'[') {
                            cfg.services[si].exec = json_array_words(&all[1..all.len().saturating_sub(1)]);
                        } else {
                            cfg.services[si].exec = split_words(&all);
                        }
                    }
                    b"PERSIST" => { cfg.services[si].persist = one == b"true" || one == b"1" || one == b"yes"; }
                    b"USER" => { cfg.services[si].user = cfg.expand_args(&arg); }
                    b"ENV" => {
                        let ws2 = split_words(&arg);
                        if ws2.len() == 1 {
                            if let Some(p) = ws2[0].iter().position(|&c| c == b'=') {
                                cfg.services[si].env.push([&ws2[0][..p], b"=", &ws2[0][p+1..]].concat());
                            }
                        } else if ws2.len() >= 2 {
                            let key = ws2[0].clone();
                            let mut val = Vec::new();
                            for (i, w) in ws2[1..].iter().enumerate() { if i > 0 { val.push(b' '); } val.extend_from_slice(w); }
                            cfg.services[si].env.push([&key[..], b"=", &val[..]].concat());
                        }
                    }
                    b"WORKDIR" => { cfg.services[si].workdir = cfg.expand_args(&arg); }
                    b"PROVIDES" => { for w in ws { let x = cfg.expand_args(&w); cfg.services[si].provides.push(x); } }
                    b"WANTS" => { for w in ws { let x = cfg.expand_args(&w); cfg.services[si].wants.push(x); } }
                    b"IFACE" => { for w in ws { let x = cfg.expand_args(&w); cfg.services[si].ifaces.push(x); } }
                    b"PUBLISH" => { for w in ws { let x = cfg.expand_args(&w); cfg.services[si].publish.push(x); } }
                    b"RESTART" => { cfg.services[si].restart = one; }
                    b"HEALTHCHECK" => { cfg.services[si].healthcheck = cfg.expand_args(&arg); }
                    b"QUOTA" => { cfg.services[si].quota = cfg.expand_args(&arg); }
                    _ => {}
                }
                continue;
            }
            cur_svc = None;
        }
        if kw.is_empty() { continue; }
        match kw.as_slice() {
            b"ZONEFILE" | b"STAGE" | b"VOLUME" => { /* header / multi-stage / metadata */ }
            b"OS" => { cfg.os = cfg.expand_args(&arg).to_ascii_lowercase(); }
            b"RUNTIME" => { cfg.runtime = cfg.expand_args(&arg).to_ascii_lowercase(); }
            b"ARCH" => { cfg.arch = cfg.expand_args(&arg); }
            b"QUOTA" => { cfg.quota = cfg.expand_args(&arg); }
            b"DISPLAY" => { cfg.display = cfg.expand_args(&arg); }
            b"INIT" => { cfg.init = cfg.expand_args(&arg); }
            b"KERNEL" => { cfg.kernel = cfg.expand_args(&arg); }
            b"KERNEL_ARGS" => { cfg.kernel_args = cfg.expand_args(&arg); }
            b"INITRD" => { cfg.initrd = cfg.expand_args(&arg); }
            b"DISK" => { cfg.disk = cfg.expand_args(&arg); }
            b"DEVICE" => { for w in split_words(&arg) { cfg.devices.push(cfg.expand_args(&w)); } }
            b"SERVICE" => {
                let ws = split_words(&arg);
                if ws.is_empty() { console(b"[builder] SERVICE needs a name\n"); continue; }
                cfg.services.push(Svc {
                    name: ws[0].clone(), exec: Vec::new(), persist: false, user: Vec::new(), env: Vec::new(),
                    workdir: Vec::new(), provides: Vec::new(), wants: Vec::new(), ifaces: Vec::new(),
                    publish: Vec::new(), restart: Vec::new(), healthcheck: Vec::new(), quota: Vec::new(),
                });
                cur_svc = Some(cfg.services.len() - 1);
            }
            b"FROM" => {
                // Multi-stage / registry pull is a later phase; FROM only labels
                // the base (the caller already supplied the base image bytes).
            }
            b"ARG" => {
                for w in split_words(&arg) {
                    if let Some(p) = w.iter().position(|&c| c == b'=') {
                        cfg.args.push((w[..p].to_vec(), cfg.expand_args(&w[p+1..])));
                    } else {
                        cfg.args.push((w.clone(), Vec::new()));
                    }
                }
            }
            b"ENV" => {
                let ws = split_words(&arg);
                if ws.len() == 1 {
                    if let Some(p) = ws[0].iter().position(|&c| c == b'=') {
                        cfg.env.push([&ws[0][..p], b"=", &ws[0][p+1..]].concat());
                        continue;
                    }
                }
                // ENV key value...
                if ws.len() >= 2 {
                    let key = ws[0].clone();
                    let mut val = Vec::new();
                    for (i, w) in ws[1..].iter().enumerate() { if i > 0 { val.push(b' '); } val.extend_from_slice(w); }
                    cfg.env.push([&key[..], b"=", &val[..]].concat());
                }
            }
            b"WORKDIR" => {
                let w = cfg.expand_args(&arg);
                cfg.workdir = resolve_in_tree(&cfg, &w);
                let wd = cfg.workdir.clone();
                tree.put(&wd, K_DIR, 0o040755, Rc::new(Vec::new()));
            }
            b"USER" => { cfg.user = cfg.expand_args(&arg); }
            b"EXPOSE" => { for w in split_words(&arg) { cfg.expose.push(w); } }
            b"LABEL" => {
                let ws = split_words(&arg);
                if ws.len() >= 2 {
                    let k = ws[0].clone();
                    let mut v = Vec::new();
                    for (i, w) in ws[1..].iter().enumerate() { if i > 0 { v.push(b' '); } v.extend_from_slice(w); }
                    cfg.labels.push((k, cfg.expand_args(&v)));
                } else if let Some(p) = ws.first().and_then(|w| w.iter().position(|&c| c == b'=')) {
                    let w = ws[0].clone();
                    cfg.labels.push((w[..p].to_vec(), cfg.expand_args(&w[p+1..])));
                }
            }
            b"SHELL" => {
                // SHELL ["/bin/sh","-c"] — store JSON-ish args simply by words.
                let ws = split_words(&arg);
                if !ws.is_empty() { cfg.shell = ws; }
            }
            b"VOLUME" => { /* metadata only; not persisted in phase 3 */ }
            b"CMD" => {
                cfg.cmd.clear();
                if arg.first() == Some(&b'[') {
                    for w in json_array_words(&arg[1..arg.len().saturating_sub(1)]) { cfg.cmd.push(cfg.expand_args(&w)); }
                } else {
                    let mut c = cfg.shell.clone();
                    c.push(cfg.expand_args(&arg));
                    cfg.cmd = c;
                }
            }
            b"ENTRYPOINT" => {
                cfg.entrypoint.clear();
                if arg.first() == Some(&b'[') {
                    for w in json_array_words(&arg[1..arg.len().saturating_sub(1)]) { cfg.entrypoint.push(cfg.expand_args(&w)); }
                } else {
                    let mut c = cfg.shell.clone();
                    c.push(cfg.expand_args(&arg));
                    cfg.entrypoint = c;
                }
            }
            b"COPY" | b"ADD" | b"INSTALL" => {
                let ws = split_words(&arg);
                // Drop leading --flags.
                let mut rest: Vec<Vec<u8>> = Vec::new();
                for w in ws.iter() { if w.starts_with(b"--") { continue; } rest.push(w.clone()); }
                if rest.len() < 2 { console(b"[builder] COPY needs src dst\n"); continue; }
                let dst = cfg.expand_args(&rest[rest.len()-1]);
                // Source context: an embedded CUBEIMG1 in the tree at /etc/cube/context? No:
                // Phase 3 COPY/ADD reads from the build context image passed by the caller
                // as a second region named `cube-context` (parsed once).
                let ctx_bytes = unsafe { CONTEXT_BYTES.as_ref() };
                let ctx = match ctx_bytes { Some(cb) if !cb.is_empty() => match registry::parse_cubeimg(cb) { Some(t) => t, None => { console(b"[builder] bad context\n"); continue; } }, _ => { console(b"[builder] no context\n"); continue; } };
                let dst_abs = resolve_in_tree(&cfg, &dst);
                let mut total = 0usize;
                for s in rest[..rest.len()-1].iter() {
                    let s = cfg.expand_args(s);
                    total += copy_from_context(&mut tree, &ctx, &s, &dst_abs);
                }
                console(b"[builder] COPY -> "); putn2(total as u64); console(b" entries\n");
            }
            b"RUN" => {
                // The temporary container runs with the image's run config so far:
                // WORKDIR -> cwd, ENV -> environment (written to /etc/cube/*).
                cfg.write_run_config(&mut tree);
                let cmd = cfg.expand_args(&arg);
                if !run_step(&mut tree, &cmd, upper_slot) {
                    console(b"[builder] RUN failed\n");
                    return None;
                }
            }
            _ => { console(b"[builder] unknown directive: "); console(&kw); console(b"\n"); }
        }
    }
    // Validate service WANTS against PROVIDES in the same zone.
    let mut providers: Vec<Vec<u8>> = Vec::new();
    for sv in cfg.services.iter() { for p in sv.provides.iter() { providers.push(p.clone()); } }
    for sv in cfg.services.iter() {
        for w in sv.wants.iter() {
            if !providers.contains(w) {
                console(b"[builder] zonefile: service "); console(&sv.name); console(b" wants "); console(w); console(b" which nothing provides\n");
                return None;
            }
        }
    }
    cfg.write_run_config(&mut tree);
    tree.put(b"/tmp", K_DIR, 0o041777, Rc::new(Vec::new()));
    let out = registry::pack_tree_vec(&tree)?;
    Some(out)
}

/// Parse the zone descriptor `/etc/easy/zone.json` from a CUBEIMG1 image.
/// Returns (os, runtime, init, services) where services is a list of
/// (name, exec[0], persist).
pub struct ZoneInfo {
    pub os: Vec<u8>,
    pub runtime: Vec<u8>,
    pub init: Vec<u8>,
    /// vm boot material paths inside the image
    pub kernel: Vec<u8>,
    pub initrd: Vec<u8>,
    pub cmdline: Vec<u8>,
    pub disk: Vec<u8>,
    /// per-zone desktop id (Zonefile `DISPLAY <id>`); empty = no desktop
    pub display: Vec<u8>,
    /// services: (name, exec argv, persist)
    pub services: alloc::vec::Vec<(Vec<u8>, alloc::vec::Vec<Vec<u8>>, bool)>,
}
pub fn parse_zone_info(img: &[u8]) -> Option<ZoneInfo> {
    let tree = registry::parse_cubeimg(img)?;
    let &i = tree.idx.get(b"/etc/easy/zone.json".as_slice())?;
    let txt = tree.nodes[i].data.clone();
    let mut z = ZoneInfo { os: b"linux".to_vec(), runtime: Vec::new(), init: Vec::new(), kernel: Vec::new(), initrd: Vec::new(), cmdline: Vec::new(), disk: Vec::new(), display: Vec::new(), services: Vec::new() };
    // Minimal scanner: find "os":"...", "runtime":"...", "init":"...", and each
    // {"name":"...","exec":["...",...],"persist":bool}.
    fn str_after(b: &[u8], key: &[u8]) -> Option<Vec<u8>> {
        let mut i = 0usize;
        while i + key.len() + 1 <= b.len() {
            if &b[i..i+key.len()] == key && b[i+key.len()] == b':' {
                let mut j = i + key.len() + 1;
                while j < b.len() && (b[j] == b' ' || b[j] == b'"') { j += 1; }
                let st = j;
                while j < b.len() && b[j] != b'"' && b[j] != b',' && b[j] != b'}' { j += 1; }
                return Some(b[st..j].to_vec());
            }
            i += 1;
        }
        None
    }
    if let Some(o) = str_after(&txt, b"\"os\"") { z.os = o; }
    if let Some(r) = str_after(&txt, b"\"runtime\"") { z.runtime = r; }
    if let Some(it) = str_after(&txt, b"\"init\"") { z.init = it; }
    if let Some(v) = str_after(&txt, b"\"kernel\"") { z.kernel = v; }
    if let Some(v) = str_after(&txt, b"\"initrd\"") { z.initrd = v; }
    if let Some(v) = str_after(&txt, b"\"kernel_args\"") { z.cmdline = v; }
    if let Some(v) = str_after(&txt, b"\"disk\"") { z.disk = v; }
    if let Some(v) = str_after(&txt, b"\"display\"") { z.display = v; }
    // services array: scan each object starting at {"name":"..."} and decode
    // its name, exec argv and persist flag (balanced-brace object span).
    let mut i = 0usize;
    while i + 8 < txt.len() {
        if &txt[i..i+8] == b"{\"name\":" {
            let mut j = i + 8;
            while j < txt.len() && txt[j] != b'"' { j += 1; }
            j += 1;
            let ns = j;
            while j < txt.len() && txt[j] != b'"' { j += 1; }
            let name = txt[ns..j].to_vec();
            // object span
            let mut depth = 0i32; let mut k = i; let mut end = txt.len();
            while k < txt.len() {
                if txt[k] == b'{' { depth += 1; }
                else if txt[k] == b'}' { depth -= 1; if depth == 0 { end = k + 1; break; } }
                k += 1;
            }
            let obj = &txt[i..end];
            // exec array: "exec":[ "a", "b" ]
            let mut exec: alloc::vec::Vec<Vec<u8>> = alloc::vec::Vec::new();
            if let Some(p) = find_sub(obj, b"\"exec\":") {
                let mut q = p + 7;
                while q < obj.len() && obj[q] != b'[' { q += 1; }
                q += 1;
                let mut expect_str = true;
                while q < obj.len() && obj[q] != b']' {
                    if expect_str {
                        while q < obj.len() && obj[q] != b'"' && obj[q] != b']' { q += 1; }
                        if q >= obj.len() || obj[q] == b']' { break; }
                        q += 1;
                        let st = q;
                        while q < obj.len() && obj[q] != b'"' {
                            if obj[q] == b'\\' { q += 1; }
                            q += 1;
                        }
                        exec.push(obj[st..q].to_vec());
                        q += 1;
                        expect_str = false;
                    } else {
                        if obj[q] == b',' { expect_str = true; }
                        q += 1;
                    }
                }
            }
            let persist = str_after(obj, b"\"persist\"").map(|v| v == b"true").unwrap_or(false);
            if !name.is_empty() { z.services.push((name, exec, persist)); }
            i = end;
        } else { i += 1; }
    }
    Some(z)
}

static mut CONTEXT_BYTES: Option<Vec<u8>> = None;

/// Set the build context (CUBEIMG1 bytes) for COPY/ADD.
pub fn set_context(c: Vec<u8>) { unsafe { CONTEXT_BYTES = Some(c); } }

/// Parse the build request buffer: [u32 img_len][img pad8][u32 ctx_len][ctx pad8][dockerfile].
pub fn parse_build_req(b: &[u8]) -> Option<(Vec<u8>, Vec<u8>, Vec<u8>)> {
    if b.len() < 8 { return None; }
    let il = u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize;
    let mut o = 8usize;
    if o + il > b.len() { return None; }
    let img = b[o..o+il].to_vec(); o += (il + 7) & !7;
    if o + 4 > b.len() { return None; }
    let cl = u32::from_le_bytes([b[o], b[o+1], b[o+2], b[o+3]]) as usize; o += 4;
    if o + cl > b.len() { return None; }
    let ctx = b[o..o+cl].to_vec(); o += (cl + 7) & !7;
    let df = b[o..].to_vec();
    Some((img, ctx, df))
}

/// Build request handler invoked by cube_rs's session dispatch.
pub fn build_handle(data: Option<&[u8]>, out_slot: Option<usize>, upper_slot: Option<usize>) -> Result<u64, u32> {
    let b = data.ok_or(22u32)?;
    let (img, ctx, df) = parse_build_req(b).ok_or(22u32)?;
    let upper = upper_slot.ok_or(19u32)?;
    set_context(ctx);
    let built = build(&img, &df, upper).ok_or(5u32)?;
    let slot = out_slot.ok_or(19u32)?;
    let pages = e::region_pages(slot);
    let mut out = e::slice_at_mut(e::region_map(slot).ok_or(5u32)?, (pages as usize) * 4096);
    if built.len() > out.len() { return Err(28); }
    out[..built.len()].copy_from_slice(&built);
    Ok(built.len() as u64)
}
