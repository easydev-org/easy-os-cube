//! imagefs_rs — read-only image filesystem server for easy-cube.
//!
//! Serves a flattened rootfs image (the `CUBEIMG1` format produced by
//! `tools/cubepack.py`, and also directly consumable from OCI layer imports)
//! over the easyos `FsSession` protocol:
//!   * `SOP_SIZE` / `SOP_READ` / `SOP_STAT` (easyrt compatible)
//!   * `SOP_SET_ROOT` (badge-gated per-session root, like sqfs/minixfs)
//!   * `SOP_READDIR` (0x59)  : path@buf[0..] -> [kind u8][namelen u8][name]*
//!   * `SOP_READLINK` (0x5A) : path@buf[0..] -> symlink target bytes
//! STAT word: kind in bits 60..61 (0 file, 1 dir, 2 symlink), bit 62 = dir
//! (easyrt compatibility), size in bits 0..55.
//!
//! Image contents come from a SharedRegion capability named `cube-image`
//! (the caller builds the region and packs the image into it). The server is
//! single-tasked ring-3 code; the image region is read-only in spirit (the
//! server never writes it).
//!
//! Capability inputs (resolved by name, no numeric ids):
//!   * `fs-open`      : session OPEN endpoint (RECV), granted by the launcher
//!   * `cube-image`   : SharedRegion holding the CUBEIMG1 image (READ|WRITE map)
#![no_std]
#![no_main]
#![allow(unsafe_code)]

extern crate alloc;

use easyrt as e;

// ---- bump allocator over a static heap (imagefs only uses small path/symlink Vecs) ----
// A free-list allocator over a small static heap that grows on demand with
// untyped-backed SharedRegion arenas (the same shape as linuxserver's common
// allocator). A bump-only heap exhausted after enough path lookups from a
// full desktop session (each walk allocates Vecs that are never reclaimed).
const HEAP_SIZE: usize = 2 << 20;
const HEAP_ARENA_PAGES: u64 = 4096; // 16 MiB growth arena
#[repr(align(16))]
struct HeapMem([u8; HEAP_SIZE]);
static mut HEAP: HeapMem = HeapMem([0; HEAP_SIZE]);
const HDR: usize = 16;
#[repr(C)]
struct Blk { size: usize, next: *mut Blk }
static mut FREE_LIST: *mut Blk = core::ptr::null_mut();
const MAX_ARENAS: usize = 64;
static mut ARENAS: [usize; MAX_ARENAS] = [0; MAX_ARENAS];
static mut ARENA_N: usize = 0;
static LOCK: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
fn lock() { while LOCK.swap(true, core::sync::atomic::Ordering::Acquire) { core::hint::spin_loop(); } }
fn unlock() { LOCK.store(false, core::sync::atomic::Ordering::Release); }
unsafe fn add_block(block: *mut u8, size: usize) {
    let mut prev: *mut Blk = core::ptr::null_mut();
    let mut cur = FREE_LIST;
    while !cur.is_null() && (cur as usize) < (block as usize) { prev = cur; cur = (*cur).next; }
    let nb = block as *mut Blk;
    (*nb).size = size; (*nb).next = cur;
    if prev.is_null() { FREE_LIST = nb; } else { (*prev).next = nb; }
    if !cur.is_null() && (nb as usize) + (*nb).size == cur as usize {
        (*nb).size += (*cur).size; (*nb).next = (*cur).next;
    }
    if !prev.is_null() && (prev as usize) + (*prev).size == nb as usize {
        (*prev).size += (*nb).size; (*prev).next = (*nb).next;
    }
}
unsafe fn grow() -> bool {
    if ARENA_N >= MAX_ARENAS { return false; }
    let rgn = match e::region_create_scatter(HEAP_ARENA_PAGES) { Some(r) => r, None => return false };
    let va = match e::region_map(rgn) { Some(v) => v, None => return false };
    ARENAS[ARENA_N] = rgn; ARENA_N += 1;
    add_block(va as *mut u8, (HEAP_ARENA_PAGES as usize) * 4096);
    true
}
struct Bump;
unsafe impl core::alloc::GlobalAlloc for Bump {
    unsafe fn alloc(&self, layout: core::alloc::Layout) -> *mut u8 {
        let base = core::ptr::addr_of_mut!(HEAP) as *mut u8;
        if FREE_LIST.is_null() { add_block(base, HEAP_SIZE); }
        lock();
        let size = (layout.size().max(1) + 15) & !15;
        let align = if layout.align() < 16 { 16 } else { layout.align() };
        for _ in 0..65 {
            let mut prev: *mut Blk = core::ptr::null_mut();
            let mut cur = FREE_LIST;
            while !cur.is_null() {
                let b = cur as usize;
                let blk_size = (*cur).size;
                let user = (b + HDR + align - 1) & !(align - 1);
                let need_end = user + size;
                if need_end <= b + blk_size {
                    let next = (*cur).next;
                    let rem = b + blk_size - need_end;
                    let mut used = need_end - b;
                    if rem >= 32 {
                        let tail = need_end as *mut Blk;
                        (*tail).size = rem; (*tail).next = next;
                        if prev.is_null() { FREE_LIST = tail; } else { (*prev).next = tail; }
                    } else {
                        used = blk_size;
                        if prev.is_null() { FREE_LIST = next; } else { (*prev).next = next; }
                    }
                    let h2 = (user - HDR) as *mut usize;
                    *h2 = b; *(h2.add(1)) = used;
                    unlock();
                    return user as *mut u8;
                }
                prev = cur; cur = (*cur).next;
            }
            if !grow() { break; }
        }
        unlock();
        core::ptr::null_mut()
    }
    unsafe fn dealloc(&self, p: *mut u8, _l: core::alloc::Layout) {
        if p.is_null() { return; }
        lock();
        let h2 = p.sub(HDR) as *mut usize;
        let block = *h2 as *mut u8;
        let size = *h2.add(1);
        if size >= 16 { add_block(block, size); }
        unlock();
    }
}
#[global_allocator]
static ALLOC: Bump = Bump;

const UP: u64 = 0xC0_0001;
const BAD: u64 = 0xC0_00FF;

const KIND_FILE: u8 = 0;
const KIND_DIR: u8 = 1;
const KIND_SYMLINK: u8 = 2;

const OP_READDIR: u32 = 0x59;
const OP_READLINK: u32 = 0x5A;
const OP_READ_AT: u32 = 0x5B; // path@buf[0..], words[0]=offset, arg=buf cap -> bytes read

const MAGIC: &[u8; 8] = b"CUBEIMG1";

#[derive(Clone, Copy)]
struct Ent {
    path_off: u32,
    path_len: u32,
    kind: u8,
    mode: u32,
    size: u32,
    data_off: u32,
}

static mut ENT_OFF: usize = 0; // file offset of the entry table
static mut ENT_N: usize = 0;
static mut BLOB_OFF: usize = 0;
static mut IMG_VA: usize = 0;
static mut IMG_LEN: usize = 0;

fn rd16(b: &[u8], o: usize) -> u16 { u16::from_le_bytes([b[o], b[o + 1]]) }
fn rd32(b: &[u8], o: usize) -> u32 { u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]) }
fn rd64(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes([b[o], b[o+1], b[o+2], b[o+3], b[o+4], b[o+5], b[o+6], b[o+7]])
}

fn img() -> &'static [u8] {
    unsafe { core::slice::from_raw_parts(IMG_VA as *const u8, IMG_LEN) }
}

fn ent(i: usize) -> Ent {
    let b = img();
    let o = unsafe { ENT_OFF } + i * 24;
    Ent {
        path_off: rd32(b, o),
        path_len: rd32(b, o + 4),
        kind: b[o + 8],
        mode: rd32(b, o + 12),
        size: rd32(b, o + 16),
        data_off: rd32(b, o + 20),
    }
}

fn ent_path(e: &Ent) -> &'static [u8] {
    let b = img();
    let o = e.path_off as usize;
    let l = e.path_len as usize;
    if o + l > b.len() { return b""; }
    &b[o..o + l]
}

fn parse_image(va: usize, len: usize) -> bool {
    unsafe { IMG_VA = va; IMG_LEN = len; }
    let b = img();
    if b.len() < 32 || &b[0..8] != MAGIC { return false; }
    let n = rd32(b, 8) as usize;
    let tbl = rd32(b, 12) as usize;
    let blob = rd32(b, 16) as usize;
    if tbl < 32 || n > 100_000 || tbl + n * 24 > b.len() || blob > b.len() { return false; }
    unsafe { ENT_OFF = tbl; ENT_N = n; BLOB_OFF = blob; }
    true
}

/// Normalize an absolute session path; returns None if it tries to escape.
fn norm(path: &[u8]) -> Option<[u8; 512]> {
    let mut out = [0u8; 512];
    let mut n = 0usize;
    let mut comps: [[u8; 128]; 32] = [[0u8; 128]; 32];
    let mut clen = [0usize; 32];
    let mut nc = 0usize;
    for c in path.split(|&c| c == b'/') {
        if c.is_empty() || c == b"." { continue; }
        if c == b".." { if nc == 0 { return None; } nc -= 1; continue; }
        if nc >= 32 || c.len() >= 128 { return None; }
        comps[nc][..c.len()].copy_from_slice(c);
        clen[nc] = c.len();
        nc += 1;
    }
    out[0] = b'/';
    n = 1;
    for i in 0..nc {
        if n + 1 + clen[i] >= 512 { return None; }
        if i > 0 { out[n] = b'/'; n += 1; }
        out[n..n + clen[i]].copy_from_slice(&comps[i][..clen[i]]);
        n += clen[i];
    }
    // zero-fill remainder is already zero
    Some(out)
}

fn is_zero_path(p: &[u8]) -> bool { p.is_empty() || p == b"/" }

fn find(path: &[u8]) -> Option<usize> {
    let np = match norm(path) { Some(x) => x, None => return None };
    let want = if np[0] == b'/' && np[1] == 0 { b"/".as_slice() } else {
        let mut l = 0usize; while np[l] != 0 { l += 1; } &np[..l]
    };
    let n = unsafe { ENT_N };
    for i in 0..n {
        let e = ent(i);
        let p = ent_path(&e);
        let p = if p.is_empty() { b"/".as_slice() } else { p };
        if p == want { return Some(i); }
    }
    None
}

/// Resolve `cur` within directory `dir`: return index of child name.
fn find_child(dir_idx: Option<usize>, name: &[u8]) -> Option<usize> {
    let n = unsafe { ENT_N };
    let mut full = [0u8; 512];
    let mut fl = 0usize;
    match dir_idx {
        None => { /* root */ }
        Some(di) => {
            let e = ent(di);
            let dp = ent_path(&e);
            let dp = if dp.is_empty() { b"/" } else { dp };
            if dp != b"/" {
                fl = dp.len();
                full[..fl].copy_from_slice(dp);
            }
        }
    }
    if fl == 0 || full[fl - 1] != b'/' { full[fl] = b'/'; fl += 1; }
    if fl + name.len() >= 512 { return None; }
    full[fl..fl + name.len()].copy_from_slice(name);
    fl += name.len();
    for i in 0..n {
        let e = ent(i);
        let p = ent_path(&e);
        if p.len() == fl && &p[..] == &full[..fl] { return Some(i); }
    }
    None
}

/// Walk `path` from the session root `root_idx` (None = image root), resolving
/// symlinks along the way (bounded depth). Returns Err(errno) or Ok(Some(idx)).
fn walk(root_idx: Option<usize>, path: &[u8], follow_final: bool) -> Result<Option<usize>, u32> {
    let np = norm(path).ok_or(22u32)?;
    let mut nplen = 0usize;
    while np[nplen] != 0 { nplen += 1; }
    // The empty path is the image root.
    if nplen == 0 || (nplen == 1 && np[0] == b'/') {
        return match find(b"/") { Some(i) => Ok(Some(i)), None => Err(2) };
    }
    let mut pbuf: alloc::vec::Vec<u8> = alloc::vec::Vec::new();
    pbuf.extend_from_slice(&np[..nplen]);
    let mut d = 0u32;
    loop {
        let mut cur = root_idx;
        let mut stack = [0usize; 64];
        let mut slen = 0usize;
        let bytes = pbuf.clone();
        let mut i = 0usize;
        let mut restarted = false;
        while i < bytes.len() {
            while i < bytes.len() && bytes[i] == b'/' { i += 1; }
            if i >= bytes.len() { break; }
            let st = i;
            while i < bytes.len() && bytes[i] != b'/' { i += 1; }
            let comp = &bytes[st..i];
            if comp.is_empty() || comp == b"." { continue; }
            if comp == b".." {
                if slen > 0 { slen -= 1; cur = if slen == 0 { root_idx } else { Some(stack[slen - 1]) }; }
                continue;
            }
            let child = match find_child(cur, comp) {
                Some(c) => c,
                None => return Err(2),
            };
            let e = ent(child);
            let is_last = bytes[i..].iter().all(|&c| c == b'/');
            if e.kind == KIND_SYMLINK && (!is_last || follow_final) {
                d += 1;
                if d > 40 { return Err(40); }
                let b = img();
                let o = e.data_off as usize;
                let l = e.size as usize;
                if o + l > b.len() { return Err(5); }
                let target = &b[o..o + l];
                let mut next: alloc::vec::Vec<u8> = alloc::vec::Vec::new();
                if !target.is_empty() && target[0] == b'/' {
                    next.extend_from_slice(target);
                } else {
                    let mut base: alloc::vec::Vec<u8> = alloc::vec::Vec::new();
                    base.push(b'/');
                    if slen == 0 {
                        if let Some(ri) = root_idx {
                            let re = ent(ri);
                            let rp = ent_path(&re);
                            if rp != b"/" && !rp.is_empty() { base.extend_from_slice(rp); }
                        }
                    } else {
                        let de = ent(stack[slen - 1]);
                        let dp = ent_path(&de);
                        if dp != b"/" && !dp.is_empty() { base.extend_from_slice(dp); }
                    }
                    if base.last() != Some(&b'/') { base.push(b'/'); }
                    base.extend_from_slice(target);
                    next.extend_from_slice(&base);
                }
                next.extend_from_slice(&bytes[i..]);
                pbuf = next;
                restarted = true;
                break;
            }
            if slen < 64 { stack[slen] = child; slen += 1; }
            cur = Some(child);
            if is_last && e.kind == KIND_SYMLINK && !follow_final { return Ok(Some(child)); }
        }
        if !restarted { return Ok(cur); }
    }
}

fn session_root(roots: &[(u64, u64); 32], req: &e::Request) -> Option<usize> {
    for i in 0..32 {
        if roots[i].0 == req.session_id && roots[i].0 != 0 {
            // Validate the stored root is still a directory.
            let idx = roots[i].1 as usize;
            if idx < unsafe { ENT_N } && ent(idx).kind == KIND_DIR { return Some(idx); }
        }
    }
    None
}

struct ImageSrv { roots: [(u64, u64); 32] }

impl e::Server for ImageSrv {
    fn handle(&mut self, req: e::Request) -> e::Action {
        let op = req.op;
        let arg = req.arg;
        if op == e::fs::SOP_SET_ROOT {
            let r = match req.data {
                Some(b) => {
                    let path = e::rd_cstr(b.as_slice(), 0);
                    let label = req.label;
                    if label == 0 || e::name_hash(path) != label { Err(e::fs::ERR_INVAL) }
                    else {
                        match walk(None, path, true) {
                            Ok(Some(i)) if ent(i).kind == KIND_DIR => {
                                let mut slot = None;
                                for k in 0..32 {
                                    if self.roots[k].0 == 0 || self.roots[k].0 == req.session_id { slot = Some(k); break; }
                                }
                                if let Some(k) = slot { self.roots[k] = (req.session_id, i as u64); Ok(1) } else { Err(e::fs::ERR_NOSPC) }
                            }
                            _ => Err(e::fs::ERR_NOENT),
                        }
                    }
                }
                None => Err(e::fs::ERR_INVAL),
            };
            let rep = match r { Ok(v) => e::Reply::ok(v), Err(_) => e::Reply::err(e::fs::ERR_INVAL) };
            return e::Action::Reply(rep.word());
        }
        let root = session_root(&self.roots, &req);
        let res: Result<u64, u32> = match op {
            x if x == e::fs::SOP_SIZE => match req.data {
                Some(b) => {
                    let path = e::rd_cstr(b.as_slice(), 0);
                    match walk(root, path, true) {
                        Ok(Some(i)) => {
                            let e = ent(i);
                            if e.kind == KIND_DIR { Err(e::fs::ERR_ISDIR) } else { Ok(e.size as u64) }
                        }
                        Ok(None) => Err(e::fs::ERR_NOENT),
                        Err(er) => Err(er),
                    }
                }
                None => Err(e::fs::ERR_INVAL),
            },
            x if x == e::fs::SOP_READ => match req.data {
                Some(mut b) => {
                    let path = e::rd_cstr(b.as_slice(), 0);
                    match walk(root, path, true) {
                        Ok(Some(i)) => {
                            let e = ent(i);
                            if e.kind == KIND_DIR { Err(e::fs::ERR_ISDIR) }
                            else {
                                let hdr = e::fs::SESS_HDR;
                                if b.len() < hdr { Err(e::fs::ERR_INVAL) }
                                else {
                                    let want = core::cmp::min(arg as usize, b.len() - hdr);
                                    let size = core::cmp::min(want, e.size as usize);
                                    let src = img();
                                    let o = e.data_off as usize;
                                    if o + size > src.len() { Err(e::fs::ERR_IO) }
                                    else {
                                        b.as_mut_slice()[hdr..hdr + size].copy_from_slice(&src[o..o + size]);
                                        Ok(size as u64)
                                    }
                                }
                            }
                        }
                        Ok(None) => Err(e::fs::ERR_NOENT),
                        Err(er) => Err(er),
                    }
                }
                None => Err(e::fs::ERR_INVAL),
            },
            x if x == e::fs::SOP_STAT => match req.data {
                Some(b) => {
                    let path = e::rd_cstr(b.as_slice(), 0);
                    match walk(root, path, true) {
                        Ok(Some(i)) => {
                            let e = ent(i);
                            let mut w = (e.size as u64) & 0x00ff_ffff_ffff_ffff;
                            w |= (e.kind as u64) << 60;
                            if e.kind == KIND_DIR { w |= 1u64 << 62; }
                            Ok(w)
                        }
                        Ok(None) => Err(e::fs::ERR_NOENT),
                        Err(er) => Err(er),
                    }
                }
                None => Err(e::fs::ERR_INVAL),
            },
            x if x == OP_READDIR => match req.data {
                Some(mut b) => {
                    let path = e::rd_cstr(b.as_slice(), 0);
                    match walk(root, path, true) {
                        Ok(Some(i)) => {
                            if ent(i).kind != KIND_DIR { Err(e::fs::ERR_NOTDIR) }
                            else {
                                let hdr = e::fs::SESS_HDR;
                                let cap = core::cmp::min(arg as usize, b.len().saturating_sub(hdr));
                                if b.len() < hdr { Err(e::fs::ERR_INVAL) }
                                else {
                                    let dst = &mut b.as_mut_slice()[hdr..hdr + cap];
                                    let mut off = 0usize;
                                    // build directory prefix
                                    let de = ent(i);
                                    let dpath = ent_path(&de);
                                    let dpath = if dpath.is_empty() { b"/" } else { dpath };
                                    let n = unsafe { ENT_N };
                                    for k in 0..n {
                                        if k == i { continue; }
                                        let ce = ent(k);
                                        let cp = ent_path(&ce);
                                        let name: &[u8] = if dpath == b"/" {
                                            if cp.len() > 1 && cp[0] == b'/' && !cp[1..].contains(&b'/') { &cp[1..] } else { continue; }
                                        } else {
                                            if cp.len() > dpath.len() + 1 && &cp[..dpath.len()] == dpath && cp[dpath.len()] == b'/'
                                                && !cp[dpath.len() + 1..].contains(&b'/')
                                            { &cp[dpath.len() + 1..] } else { continue; }
                                        };
                                        if name.is_empty() || name.len() > 255 { continue; }
                                        if off + 2 + name.len() > cap { break; }
                                        dst[off] = ce.kind;
                                        dst[off + 1] = name.len() as u8;
                                        dst[off + 2..off + 2 + name.len()].copy_from_slice(name);
                                        off += 2 + name.len();
                                    }
                                    Ok(off as u64)
                                }
                            }
                        }
                        Ok(None) => Err(e::fs::ERR_NOENT),
                        Err(er) => Err(er),
                    }
                }
                None => Err(e::fs::ERR_INVAL),
            },
            x if x == OP_READ_AT => match req.data {
                Some(mut b) => {
                    let path = e::rd_cstr(b.as_slice(), 0);
                    let off = if req.words.len() >= 1 { req.words[0] as usize } else { 0 };
                    match walk(root, path, true) {
                        Ok(Some(i)) => {
                            let e = ent(i);
                            if e.kind == KIND_DIR { Err(e::fs::ERR_ISDIR) }
                            else {
                                let hdr = e::fs::SESS_HDR;
                                if b.len() < hdr { Err(e::fs::ERR_INVAL) }
                                else if off >= e.size as usize { Ok(0) }
                                else {
                                    let cap = core::cmp::min(arg as usize, b.len() - hdr);
                                    let size = core::cmp::min(cap, e.size as usize - off);
                                    let src = img();
                                    let o = e.data_off as usize + off;
                                    if o + size > src.len() { Err(e::fs::ERR_IO) }
                                    else {
                                        b.as_mut_slice()[hdr..hdr + size].copy_from_slice(&src[o..o + size]);
                                        Ok(size as u64)
                                    }
                                }
                            }
                        }
                        Ok(None) => Err(e::fs::ERR_NOENT),
                        Err(er) => Err(er),
                    }
                }
                None => Err(e::fs::ERR_INVAL),
            },
            x if x == OP_READLINK => match req.data {
                Some(mut b) => {
                    let path = e::rd_cstr(b.as_slice(), 0);
                    // resolve the final component WITHOUT following it
                    match walk(root, path, false) {
                        Ok(Some(i)) => {
                            let e = ent(i);
                            if e.kind != KIND_SYMLINK { Err(e::fs::ERR_INVAL) }
                            else {
                                let hdr = e::fs::SESS_HDR;
                                if b.len() < hdr { Err(e::fs::ERR_INVAL) }
                                else {
                                    let cap = core::cmp::min(arg as usize, b.len() - hdr);
                                    let n = core::cmp::min(e.size as usize, cap);
                                    let src = img();
                                    let o = e.data_off as usize;
                                    if o + n > src.len() { Err(e::fs::ERR_IO) }
                                    else {
                                        b.as_mut_slice()[hdr..hdr + n].copy_from_slice(&src[o..o + n]);
                                        Ok(n as u64)
                                    }
                                }
                            }
                        }
                        Ok(None) => Err(e::fs::ERR_NOENT),
                        Err(er) => Err(er),
                    }
                }
                None => Err(e::fs::ERR_INVAL),
            },
            _ => Err(e::fs::ERR_INVAL),
        };
        let rep = match res { Ok(v) => e::Reply::ok(v), Err(er) => e::Reply::err(er) };
        e::Action::Reply(rep.word())
    }
}

fn main() -> ! {
    e::log(UP);
    // Map the image region granted by the launcher.
    let slot = match e::cap_slot_named(e::CAP_REGION, b"cube-image")
        .or_else(|| e::cap_slot_named(e::CAP_SHAREDPAGE, b"cube-image"))
    {
        Some(s) => s,
        None => { e::log(BAD | (1 << 16)); e::exit(1) }
    };
    let (va, len) = if e::cap_slot_named(e::CAP_REGION, b"cube-image").is_some() {
        let pages = e::region_pages(slot);
        match e::region_map(slot) { Some(v) => (v, pages * 4096), None => { e::log(BAD | (2 << 16)); e::exit(1) } }
    } else {
        match e::map_shared(slot) { Some(v) => (v, 4096), None => { e::log(BAD | (2 << 16)); e::exit(1) } }
    };
    if !parse_image(va, len) { e::log(BAD | (3 << 16)); e::exit(1); }
    e::log(UP + 2);
    let ep = match e::endpoint_named(b"fs-open").or_else(|| e::endpoint_named(b"fs-open-send")) {
        Some(x) => x,
        None => { e::log(BAD | (4 << 16)); e::exit(1) }
    };
    e::serve_server_session(ep, ImageSrv { roots: [(0, 0); 32] })
}

e::easy_entry!(main);
