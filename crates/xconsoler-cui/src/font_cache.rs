//! Mtime-validated disk/in-process font discovery cache and cached `.ttc/.otc`
//! face index lookup (zero external crate dependencies).

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, UNIX_EPOCH};

pub(crate) use crate::font_mmap::{load_font_bytes, FontBytes};

const MAX_CACHE_FILE_BYTES: u64 = 256 * 1024;
const CACHE_HEADER: &str = "xc-font-cache-v2";
const CACHE_FILE_NAME: &str = "fonts_v2.cache";
const SYSTEM_DIR_TTL: Duration = Duration::from_secs(2);

fn cache_dir() -> Option<PathBuf> {
    if let Some(xdg) = std::env::var_os("XDG_CACHE_HOME").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(xdg).join("xconsoler"));
    }
    let home = std::env::var_os("HOME").filter(|v| !v.is_empty())?;
    Some(PathBuf::from(home).join(".cache").join("xconsoler"))
}

#[cfg(unix)]
fn dir_identity(path: &Path) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let m = fs::metadata(path).ok()?;
    Some((m.dev(), m.ino()))
}

fn collect_dir_tree(
    dir: &Path,
    depth: u8,
    visited: &mut HashSet<(u64, u64)>,
    out: &mut Vec<PathBuf>,
) {
    #[cfg(unix)]
    if let Some(id) = dir_identity(dir) {
        if !visited.insert(id) {
            return;
        }
    }
    #[cfg(not(unix))]
    let _ = &visited;
    out.push(dir.to_path_buf());
    if depth >= 4 {
        return;
    }
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    let mut subdirs: Vec<PathBuf> = rd
        .flatten()
        .filter_map(|e| {
            let p = e.path();
            let is_dir = e
                .file_type()
                .map(|ft| ft.is_dir() || (ft.is_symlink() && p.is_dir()))
                .unwrap_or(false);
            is_dir.then_some(p)
        })
        .collect();
    subdirs.sort();
    for sub in subdirs {
        collect_dir_tree(&sub, depth + 1, visited, out);
    }
}

fn read_capped_cache(path: &Path) -> Option<String> {
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_CACHE_FILE_BYTES {
        return None;
    }
    fs::read_to_string(path).ok()
}

fn hash_paths_mtimes(paths: &[PathBuf]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mix = |h: &mut u64, v: u64| {
        *h ^= v;
        *h = h.wrapping_mul(0x0000_0100_0000_01b3);
    };
    for p in paths {
        for &b in p.as_os_str().as_encoded_bytes() {
            mix(&mut h, b as u64);
        }
        match fs::metadata(p).and_then(|m| m.modified()) {
            Ok(t) => {
                if let Ok(dur) = t.duration_since(UNIX_EPOCH) {
                    mix(&mut h, dur.as_secs());
                    mix(&mut h, dur.subsec_nanos() as u64);
                }
            }
            Err(_) => mix(&mut h, 0xDEAD),
        }
    }
    h
}

fn is_system_readonly_dir(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        fs::metadata(path)
            .map(|m| m.is_dir() && m.uid() == 0 && (m.permissions().mode() & 0o022) == 0)
            .unwrap_or(false)
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        false
    }
}

struct MemEntry {
    roots: Vec<PathBuf>,
    sys_dirs: Vec<PathBuf>,
    sys_stamp: u64,
    sys_checked_at: Instant,
    user_dirs: Vec<PathBuf>,
    user_stamp: u64,
    mono: Vec<PathBuf>,
    ui: Vec<PathBuf>,
}

fn build_mem_entry(
    roots: &[PathBuf],
    watched_dirs: &[PathBuf],
    mono: Vec<PathBuf>,
    ui: Vec<PathBuf>,
) -> MemEntry {
    let mut sys_dirs = Vec::new();
    let mut user_dirs = Vec::new();
    for d in watched_dirs {
        if is_system_readonly_dir(d) {
            sys_dirs.push(d.clone());
        } else {
            user_dirs.push(d.clone());
        }
    }
    let sys_stamp = hash_paths_mtimes(&sys_dirs);
    let user_stamp = hash_paths_mtimes(&user_dirs);
    MemEntry {
        roots: roots.to_vec(),
        sys_dirs,
        sys_stamp,
        sys_checked_at: Instant::now(),
        user_dirs,
        user_stamp,
        mono,
        ui,
    }
}

fn mem_cache() -> &'static Mutex<Option<MemEntry>> {
    static MEM: OnceLock<Mutex<Option<MemEntry>>> = OnceLock::new();
    MEM.get_or_init(|| Mutex::new(None))
}

fn ttc_cache_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

/// Lookup cached `(mono, ui)` font paths for `dirs`. User-writable directories
/// are mtime-checked on every call (0ms invalidation); root-owned read-only
/// system font directories reuse a 2-second monotonic TTL to avoid 25+ `stat`
/// syscalls on hot discovery loops.
pub(crate) fn lookup_discovered(dirs: &[PathBuf]) -> Option<(Vec<PathBuf>, Vec<PathBuf>)> {
    if let Ok(mut guard) = mem_cache().lock() {
        if let Some(ref mut entry) = *guard {
            if entry.roots == dirs && hash_paths_mtimes(&entry.user_dirs) == entry.user_stamp {
                let now = Instant::now();
                let sys_fresh = now.saturating_duration_since(entry.sys_checked_at) < SYSTEM_DIR_TTL;
                let sys_ok = if sys_fresh {
                    true
                } else if hash_paths_mtimes(&entry.sys_dirs) == entry.sys_stamp
                    && entry.mono.iter().all(|p| p.is_file())
                    && entry.ui.iter().all(|p| p.is_file())
                {
                    entry.sys_checked_at = now;
                    true
                } else {
                    false
                };
                if sys_ok {
                    return Some((entry.mono.clone(), entry.ui.clone()));
                }
            }
        }
    }
    let path = cache_dir()?.join(CACHE_FILE_NAME);
    let raw = read_capped_cache(&path)?;
    let mut lines = raw.lines();
    if lines.next()? != CACHE_HEADER {
        return None;
    }
    let expected_stamp = u64::from_str_radix(lines.next()?, 16).ok()?;
    let mut cached_roots = Vec::new();
    let mut watched_dirs = Vec::new();
    let mut mono = Vec::new();
    let mut ui = Vec::new();
    for line in lines {
        if let Some(p) = line.strip_prefix("R\t") {
            cached_roots.push(PathBuf::from(p));
        } else if let Some(p) = line.strip_prefix("D\t") {
            watched_dirs.push(PathBuf::from(p));
        } else if let Some(p) = line.strip_prefix("M\t") {
            let pb = PathBuf::from(p);
            if !pb.is_file() {
                return None;
            }
            mono.push(pb);
        } else if let Some(p) = line.strip_prefix("U\t") {
            let pb = PathBuf::from(p);
            if !pb.is_file() {
                return None;
            }
            ui.push(pb);
        }
    }
    if cached_roots != dirs
        || watched_dirs.is_empty()
        || (mono.is_empty() && ui.is_empty())
    {
        return None;
    }
    if hash_paths_mtimes(&watched_dirs) != expected_stamp {
        return None;
    }
    if let Ok(mut guard) = mem_cache().lock() {
        *guard = Some(build_mem_entry(dirs, &watched_dirs, mono.clone(), ui.clone()));
    }
    Some((mono, ui))
}

/// Persist discovered `(mono, ui)` font paths and watched subdirectories.
pub(crate) fn store_discovered(dirs: &[PathBuf], mono: &[PathBuf], ui: &[PathBuf]) {
    let mut watched_dirs = Vec::new();
    let mut visited = HashSet::new();
    for d in dirs {
        collect_dir_tree(d, 0, &mut visited, &mut watched_dirs);
    }
    let stamp = hash_paths_mtimes(&watched_dirs);
    if let Ok(mut guard) = mem_cache().lock() {
        *guard = Some(build_mem_entry(dirs, &watched_dirs, mono.to_vec(), ui.to_vec()));
    }
    // Persist to user disk cache ONLY for the real system font roots so custom
    // directories (e.g. unit tests) never overwrite the global system cache.
    if (mono.is_empty() && ui.is_empty()) || dirs != crate::font_discover::system_font_dirs().as_slice() {
        return;
    }
    let Some(dir) = cache_dir() else {
        return;
    };
    let _ = fs::create_dir_all(&dir);
    let mut out = String::with_capacity(1024);
    out.push_str(CACHE_HEADER);
    out.push('\n');
    out.push_str(&format!("{stamp:016x}\n"));
    for r in dirs {
        out.push_str("R\t");
        out.push_str(&r.to_string_lossy());
        out.push('\n');
    }
    for d in &watched_dirs {
        out.push_str("D\t");
        out.push_str(&d.to_string_lossy());
        out.push('\n');
    }
    for p in mono {
        out.push_str("M\t");
        out.push_str(&p.to_string_lossy());
        out.push('\n');
    }
    for p in ui {
        out.push_str("U\t");
        out.push_str(&p.to_string_lossy());
        out.push('\n');
    }
    atomic_write(&dir.join(CACHE_FILE_NAME), out.as_bytes());
}

fn file_stamp(path: &Path) -> Option<(u64, u32, u64)> {
    let meta = fs::metadata(path).ok()?;
    let dur = meta.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
    Some((dur.as_secs(), dur.subsec_nanos(), meta.len()))
}

type TtcCacheValue = ((u64, u32, u64), u32);

fn ttc_mem_cache() -> &'static Mutex<HashMap<PathBuf, TtcCacheValue>> {
    static MEM: OnceLock<Mutex<HashMap<PathBuf, TtcCacheValue>>> = OnceLock::new();
    MEM.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Look up cached Regular/SC face index for a `.ttc/.otc` collection,
/// validating `(mtime, len)` in both in-process and on-disk caches.
pub(crate) fn lookup_ttc_face_index(path: &Path) -> Option<u32> {
    let stamp = file_stamp(path)?;
    if let Ok(guard) = ttc_mem_cache().lock() {
        if let Some(&(cached_stamp, idx)) = guard.get(path) {
            if cached_stamp == stamp {
                return Some(idx);
            }
        }
    }
    let (secs, nanos, len) = stamp;
    let key = format!("{}\t{secs}.{nanos}\t{len}\t", path.to_string_lossy());
    let _guard = ttc_cache_lock().lock().ok()?;
    let raw = read_capped_cache(&cache_dir()?.join("ttc_idx_v1.cache"))?;
    for line in raw.lines() {
        if let Some(rest) = line.strip_prefix(&key) {
            if let Ok(idx) = rest.trim().parse::<u32>() {
                if let Ok(mut m) = ttc_mem_cache().lock() {
                    m.insert(path.to_path_buf(), (stamp, idx));
                }
                return Some(idx);
            }
        }
    }
    None
}

/// Record resolved `.ttc/.otc` face index in memory and on disk (mutex-guarded atomic RMW).
pub(crate) fn store_ttc_face_index(path: &Path, idx: u32) {
    let Some(stamp) = file_stamp(path) else {
        return;
    };
    let (secs, nanos, len) = stamp;
    if let Ok(mut m) = ttc_mem_cache().lock() {
        m.insert(path.to_path_buf(), (stamp, idx));
    }
    let Some(dir) = cache_dir() else {
        return;
    };
    let Ok(_guard) = ttc_cache_lock().lock() else {
        return;
    };
    let _ = fs::create_dir_all(&dir);
    let cache_path = dir.join("ttc_idx_v1.cache");
    let prefix = format!("{}\t", path.to_string_lossy());
    let mut lines: Vec<String> = read_capped_cache(&cache_path)
        .unwrap_or_default()
        .lines()
        .filter(|l| !l.starts_with(&prefix))
        .map(str::to_string)
        .collect();
    lines.push(format!("{prefix}{secs}.{nanos}\t{len}\t{idx}"));
    let body = lines.join("\n") + "\n";
    atomic_write(&cache_path, body.as_bytes());
}

fn atomic_write(path: &Path, bytes: &[u8]) {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let mut tmp = path.as_os_str().to_os_string();
    tmp.push(format!(".{}.{}.tmp", std::process::id(), n));
    let tmp = PathBuf::from(tmp);
    if fs::write(&tmp, bytes).is_ok() && fs::rename(&tmp, path).is_err() {
        let _ = fs::remove_file(&tmp);
    }
}
