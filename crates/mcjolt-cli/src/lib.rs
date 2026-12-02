//! Core of mcjolt: Tiny v2 remapping, JVM attach and agent discovery.
//!
//! Both front ends sit on top of this: the command line tool (`src/main.rs`)
//! and the windowed converter (`src/bin/mcjolt-gui.rs`).

use std::collections::{HashMap, HashSet};
use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

/// Summary of one remap run, for a human-readable report.
pub struct RemapReport {
    pub source: String,
    pub target: String,
    pub class_names: usize,
    pub class_files: usize,
    pub rewritten: usize,
    pub renamed: usize,
}

/// What happened during one attach, so a caller can log it.
pub struct AttachReport {
    pub library: PathBuf,
    pub jcmd: String,
    pub output: String,
}

struct Mappings {
    source: String,
    target: String,
    classes: HashMap<String, String>,
}

/// Namespace columns of a Tiny v2 header (`tiny<TAB>2<TAB>0<TAB><ns>...`).
pub fn namespaces(text: &str) -> Result<Vec<String>, String> {
    let header = text.lines().next().ok_or("mappings file is empty")?;
    let columns: Vec<&str> = header.split('\t').collect();
    if columns.len() < 4 || columns[0] != "tiny" || columns[1] != "2" {
        return Err("expected a Tiny v2 header: tiny<TAB>2<TAB>0<TAB><ns>...".into());
    }
    Ok(columns[3..].iter().map(|ns| ns.to_string()).collect())
}

/// Rewrite `input` from the first mapping namespace into `to`, writing `out`.
pub fn remap_jar(
    input: &Path,
    mappings_path: &Path,
    to: &str,
    out: &Path,
) -> Result<RemapReport, String> {
    if input == out {
        return Err("input and output jar must be different files".into());
    }

    let text = fs::read_to_string(mappings_path)
        .map_err(|e| format!("read {}: {e}", mappings_path.display()))?;
    let mapping = parse_tiny(&text, to)?;

    let file = File::open(input).map_err(|e| format!("open {}: {e}", input.display()))?;
    let mut archive =
        ZipArchive::new(file).map_err(|e| format!("read jar {}: {e}", input.display()))?;

    let out_file = File::create(out).map_err(|e| format!("create {}: {e}", out.display()))?;
    let mut writer = ZipWriter::new(out_file);
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);

    let mut classes = 0usize;
    let mut rewritten = 0usize;
    let mut renamed = 0usize;

    for i in 0..archive.len() {
        let mut entry = archive.by_index(i).map_err(|e| format!("entry {i}: {e}"))?;
        if entry.is_dir() {
            continue;
        }
        let name = entry.name().to_string();
        let mut data = Vec::new();
        entry
            .read_to_end(&mut data)
            .map_err(|e| format!("read {name}: {e}"))?;

        let new_name = remap_entry_name(&name, &mapping.classes);
        if name.ends_with(".class") {
            classes += 1;
            let remapped = remap_class(&data, &mapping.classes)
                .map_err(|e| format!("{name}: {e}"))?;
            if remapped != data {
                rewritten += 1;
            }
            data = remapped;
        }
        if new_name != name {
            renamed += 1;
        }

        writer
            .start_file(new_name, options)
            .map_err(|e| format!("write entry: {e}"))?;
        writer
            .write_all(&data)
            .map_err(|e| format!("write entry: {e}"))?;
    }

    writer.finish().map_err(|e| format!("finish {}: {e}", out.display()))?;

    Ok(RemapReport {
        source: mapping.source,
        target: mapping.target,
        class_names: mapping.classes.len(),
        class_files: classes,
        rewritten,
        renamed,
    })
}

fn parse_tiny(text: &str, target_ns: &str) -> Result<Mappings, String> {
    let all = namespaces(text)?;
    let target_index = all
        .iter()
        .position(|ns| ns == target_ns)
        .ok_or_else(|| {
            format!(
                "namespace {target_ns:?} is not in the mapping header ({})",
                all.join(", ")
            )
        })?;
    let source = all[0].clone();

    let mut classes = HashMap::new();
    for line in text.lines() {
        if !line.starts_with("c\t") {
            continue;
        }
        let parts: Vec<&str> = line.split('\t').collect();
        if parts.len() < 1 + all.len() {
            continue;
        }
        let from = parts[1].trim();
        let to = parts[1 + target_index].trim();
        if from.is_empty() || to.is_empty() || from == to {
            continue;
        }
        classes.insert(from.to_string(), to.to_string());
    }

    if classes.is_empty() {
        return Err("mappings file contained no usable `c` lines".into());
    }

    Ok(Mappings {
        source,
        target: target_ns.to_string(),
        classes,
    })
}

fn remap_entry_name(name: &str, map: &HashMap<String, String>) -> String {
    let Some(stem) = name.strip_suffix(".class") else {
        return name.to_string();
    };
    let mapped = map.get(stem).cloned().or_else(|| {
        // Inner classes: if the exact name is unmapped, remap the outer name and
        // keep the `$Inner` suffix.
        let cut = stem.find('$')?;
        map.get(&stem[..cut])
            .map(|outer| format!("{outer}{}", &stem[cut..]))
    });
    match mapped {
        Some(new_stem) => format!("{new_stem}.class"),
        None => name.to_string(),
    }
}

enum CpEntry {
    Utf8(Vec<u8>),
    Raw(Vec<u8>),
}

/// Rewrite every class reference in a `.class` file without touching a single
/// constant pool index.
///
/// The constant pool is parsed entry by entry; UTF8 payloads that act as class
/// names or descriptors are rewritten, everything else (including the bytecode,
/// which only holds indices) is copied verbatim. UTF8 entries used by
/// `CONSTANT_String` are never rewritten, so `"net.minecraft.class_123"`-style
/// string literals keep their meaning.
fn remap_class(bytes: &[u8], map: &HashMap<String, String>) -> Result<Vec<u8>, String> {
    if bytes.len() < 10 || &bytes[0..4] != b"\xCA\xFE\xBA\xBE" {
        return Err("not a Java class file (bad magic)".into());
    }
    let count = u16_at(bytes, 8)? as usize;
    let mut offset = 10usize;
    let mut pool: Vec<Option<CpEntry>> = vec![None];
    let mut index = 1usize;

    while index < count {
        let tag = *bytes.get(offset).ok_or("truncated constant pool")?;
        match tag {
            1 => {
                let len = u16_at(bytes, offset + 1)? as usize;
                let start = offset + 3;
                let end = start
                    .checked_add(len)
                    .ok_or("constant pool overflow")?;
                if end > bytes.len() {
                    return Err("truncated UTF8 entry".into());
                }
                pool.push(Some(CpEntry::Utf8(bytes[start..end].to_vec())));
                offset = end;
            }
            3 | 4 => {
                pool.push(Some(CpEntry::Raw(slice(bytes, offset, 5)?)));
                offset += 5;
            }
            5 | 6 => {
                pool.push(Some(CpEntry::Raw(slice(bytes, offset, 9)?)));
                pool.push(None);
                offset += 9;
                index += 1;
            }
            // Class, String, MethodType, Module, Package: tag + u2 index.
            7 | 8 | 16 | 19 | 20 => {
                pool.push(Some(CpEntry::Raw(slice(bytes, offset, 3)?)));
                offset += 3;
            }
            9 | 10 | 11 | 12 | 17 | 18 => {
                pool.push(Some(CpEntry::Raw(slice(bytes, offset, 5)?)));
                offset += 5;
            }
            15 => {
                pool.push(Some(CpEntry::Raw(slice(bytes, offset, 4)?)));
                offset += 4;
            }
            other => return Err(format!("unknown constant pool tag {other}")),
        }
        index += 1;
    }
    let pool_end = offset;

    // A UTF8 entry is often shared: javac emits one payload for both the class
    // name (`CONSTANT_Class`) and an identical string literal
    // (`CONSTANT_String`). The literal must keep its text while the class name
    // must be remapped, so such a payload is cloned and the `CONSTANT_String`
    // entry is pointed at the clone. Appending keeps every existing index valid.
    let mut class_name_utf8: HashSet<usize> = HashSet::new();
    for entry in pool.iter().flatten() {
        if let CpEntry::Raw(raw) = entry {
            if raw[0] == 7 {
                class_name_utf8.insert(u16_at(raw, 1)? as usize);
            }
        }
    }

    let mut string_payloads: Vec<usize> = Vec::new();
    for entry in pool.iter().flatten() {
        if let CpEntry::Raw(raw) = entry {
            if raw[0] == 8 {
                string_payloads.push(u16_at(raw, 1)? as usize);
            }
        }
    }

    let base = pool.len();
    let mut protected: HashSet<usize> = string_payloads.iter().copied().collect();
    let mut appended: Vec<CpEntry> = Vec::new();
    let mut patched: HashMap<usize, u16> = HashMap::new();
    let mut clones: HashMap<usize, u16> = HashMap::new();

    for (entry_index, entry) in pool.iter().enumerate() {
        let Some(entry) = entry else { continue };
        let CpEntry::Raw(raw) = entry else { continue };
        if raw[0] != 8 {
            continue;
        }
        let utf8_index = u16_at(raw, 1)? as usize;
        if !class_name_utf8.contains(&utf8_index) {
            continue;
        }
        let clone_index = match clones.get(&utf8_index) {
            Some(index) => *index,
            None => {
                let payload = match pool.get(utf8_index) {
                    Some(Some(CpEntry::Utf8(payload))) => payload.clone(),
                    _ => return Err("CONSTANT_String points at a non-UTF8 entry".into()),
                };
                let index = base + appended.len();
                if index > u16::MAX as usize {
                    return Err("constant pool would overflow".into());
                }
                appended.push(CpEntry::Utf8(payload));
                clones.insert(utf8_index, index as u16);
                index as u16
            }
        };
        patched.insert(entry_index, clone_index);
        protected.remove(&utf8_index);
    }

    let new_count = base + appended.len();
    if new_count > u16::MAX as usize {
        return Err("constant pool would overflow".into());
    }

    let mut out = Vec::with_capacity(bytes.len() + 64);
    out.extend_from_slice(&bytes[0..8]); // magic, minor, major
    out.extend_from_slice(&(new_count as u16).to_be_bytes());
    for (idx, entry) in pool.iter().enumerate().skip(1) {
        match entry {
            None => {}
            Some(CpEntry::Raw(raw)) => match patched.get(&idx) {
                Some(new_index) => {
                    out.push(8);
                    out.extend_from_slice(&new_index.to_be_bytes());
                }
                None => out.extend_from_slice(raw),
            },
            Some(CpEntry::Utf8(payload)) => {
                let rewritten = if protected.contains(&idx) {
                    None
                } else {
                    std::str::from_utf8(payload)
                        .ok()
                        .and_then(|text| remap_utf8(text, map))
                };
                let emitted: &[u8] = match &rewritten {
                    Some(text) => text.as_bytes(),
                    None => payload,
                };
                let len = u16::try_from(emitted.len())
                    .map_err(|_| "UTF8 entry exceeds 65535 bytes")?;
                out.push(1);
                out.extend_from_slice(&len.to_be_bytes());
                out.extend_from_slice(emitted);
            }
        }
    }
    for entry in &appended {
        if let CpEntry::Utf8(payload) = entry {
            let len = u16::try_from(payload.len())
                .map_err(|_| "UTF8 entry exceeds 65535 bytes")?;
            out.push(1);
            out.extend_from_slice(&len.to_be_bytes());
            out.extend_from_slice(payload);
        }
    }
    out.extend_from_slice(&bytes[pool_end..]);
    Ok(out)
}

/// Map an internal class name, or a descriptor/signature that contains class
/// names (`Lnet/minecraft/class_123;`, `(Lclass_1;I)V`, `Ljava/util/List<Lx;>;`).
fn remap_utf8(text: &str, map: &HashMap<String, String>) -> Option<String> {
    if let Some(mapped) = map.get(text) {
        return Some(mapped.clone());
    }
    if !text.contains('L') {
        return None;
    }

    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0usize;
    let mut changed = false;
    while i < chars.len() {
        if chars[i] == 'L' && i + 1 < chars.len() {
            let mut j = i + 1;
            while j < chars.len() && chars[j] != ';' && chars[j] != '<' {
                j += 1;
            }
            let name: String = chars[i + 1..j].iter().collect();
            out.push('L');
            match map.get(&name) {
                Some(mapped) => {
                    out.push_str(mapped);
                    changed = true;
                }
                None => out.push_str(&name),
            }
            i = j;
        } else {
            out.push(chars[i]);
            i += 1;
        }
    }

    if changed {
        Some(out)
    } else {
        None
    }
}

/// Load a JVMTI agent into a running JVM through `jcmd <pid> JVMTI.agent_load`.
pub fn attach(pid: &str, lib: &str, jcmd: Option<&str>) -> Result<AttachReport, String> {
    let pid = pid.trim();
    if pid.is_empty() {
        return Err("missing PID (jps or the task manager shows the java process id)".into());
    }
    if !pid.chars().all(|c| c.is_ascii_digit()) {
        return Err(format!("PID {pid:?} is not a number"));
    }

    let library = absolute(lib)?;
    if !library.is_file() {
        return Err(format!("agent library not found: {}", library.display()));
    }

    let jcmd = jcmd
        .map(|value| value.to_string())
        .or_else(|| env::var("JCMD").ok())
        .unwrap_or_else(|| "jcmd".to_string());

    let output = Command::new(&jcmd)
        .arg(pid)
        .arg("JVMTI.agent_load")
        .arg(&library)
        .output()
        .map_err(|e| format!("run {jcmd}: {e} (is a JDK on PATH, or pass --jcmd?)"))?;

    let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&output.stderr));

    if !output.status.success() {
        return Err(format!(
            "{jcmd} exited with {}; check that the PID is a Java process, that jcmd comes from the same JDK \
             as the game, and that the agent architecture matches the JVM",
            output.status
        ));
    }

    Ok(AttachReport {
        library,
        jcmd,
        output: text,
    })
}

/// Path of the built agent library, looked up next to the exe and in `target/`.
pub fn agent_path() -> Result<PathBuf, String> {
    if let Some(path) = env::var_os("MCJOLT_AGENT") {
        return Ok(PathBuf::from(path));
    }
    find_beside(agent_file_name()).map_err(|_| {
        format!(
            "{} not found; build it with `cargo build --release -p mcjolt-agent`",
            agent_file_name()
        )
    })
}

/// Path of the stub DLL that `pack_jar` turns into a jar-carrying DLL.
pub fn payload_host_path() -> Result<PathBuf, String> {
    if let Some(path) = env::var_os("MCJOLT_HOST") {
        return Ok(PathBuf::from(path));
    }
    find_beside(payload_host_file_name()).map_err(|_| {
        format!(
            "{} not found; build it with `cargo build --release -p mcjolt-jarhost`",
            payload_host_file_name()
        )
    })
}

pub fn payload_host_file_name() -> &'static str {
    if cfg!(windows) {
        "mcjolt_payload_host.dll"
    } else if cfg!(target_os = "macos") {
        "libmcjolt_payload_host.dylib"
    } else {
        "libmcjolt_payload_host.so"
    }
}

/// Look for `file_name` next to the running exe, then in `target/release` and
/// `target/debug` of the directories above it (works from a cargo build tree).
fn find_beside(file_name: &str) -> Result<PathBuf, String> {
    let exe = env::current_exe().map_err(|e| format!("current exe: {e}"))?;
    let mut dir = exe.parent().map(Path::to_path_buf);

    while let Some(current) = dir {
        let candidates = [
            current.join(file_name),
            current.join("target").join("release").join(file_name),
            current.join("target").join("debug").join(file_name),
        ];
        for candidate in candidates {
            if candidate.is_file() {
                return Ok(candidate);
            }
        }
        dir = current.parent().map(Path::to_path_buf);
    }

    Err(format!("{file_name} not found"))
}

pub fn agent_file_name() -> &'static str {
    if cfg!(windows) {
        "mcjolt_agent.dll"
    } else if cfg!(target_os = "macos") {
        "libmcjolt_agent.dylib"
    } else {
        "libmcjolt_agent.so"
    }
}

// ---------------------------------------------------------------------------
// jar -> DLL packaging
// ---------------------------------------------------------------------------

/// Trailer of a packed DLL, read from the end of the file by the payload host.
/// Layout: `abi u32 | jar_len u64 | name_len u32 | "MCJOLTD1"`.
pub const PAYLOAD_MAGIC: &[u8; 8] = b"MCJOLTD1";
pub const PAYLOAD_FOOTER_LEN: usize = 24;
pub const PAYLOAD_ABI: u32 = 1;

/// Result of embedding a jar inside the stub DLL.
pub struct PackReport {
    pub host: PathBuf,
    pub output: PathBuf,
    pub jar_name: String,
    pub jar_size: u64,
    pub dll_size: u64,
}

/// Build `<out>` as the payload host DLL plus the jar bytes and a footer.
///
/// The result is a normal, loadable 64-bit DLL: `LoadLibrary` + `GetProcAddress`
/// expose `mcjolt_payload_size`, `mcjolt_payload_ptr`, `mcjolt_extract_wide`, and
/// friends, so the jar can be read or written back out from native code.
pub fn pack_jar(jar: &Path, out: &Path, host: Option<&Path>) -> Result<PackReport, String> {
    let host_path = match host {
        Some(path) => path.to_path_buf(),
        None => payload_host_path()?,
    };
    if !host_path.is_file() {
        return Err(format!("payload host not found: {}", host_path.display()));
    }
    if jar == out {
        return Err("output DLL must be a different file than the jar".into());
    }
    if host_path == out {
        return Err("output DLL must not overwrite the payload host".into());
    }

    let jar_bytes = fs::read(jar).map_err(|e| format!("read {}: {e}", jar.display()))?;
    if jar_bytes.len() < 22 || &jar_bytes[0..2] != b"PK" {
        return Err(format!(
            "{} is not a jar/zip file (no PK header)",
            jar.display()
        ));
    }
    let jar_name = jar
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_else(|| "payload.jar".into());

    fs::copy(&host_path, out).map_err(|e| format!("create {}: {e}", out.display()))?;
    let mut file = OpenOptions::new()
        .append(true)
        .open(out)
        .map_err(|e| format!("open {} for append: {e}", out.display()))?;
    file.write_all(&jar_bytes)
        .map_err(|e| format!("write {}: {e}", out.display()))?;
    file.write_all(jar_name.as_bytes())
        .map_err(|e| format!("write {}: {e}", out.display()))?;

    let mut footer = [0u8; PAYLOAD_FOOTER_LEN];
    footer[0..4].copy_from_slice(&PAYLOAD_ABI.to_le_bytes());
    footer[4..12].copy_from_slice(&(jar_bytes.len() as u64).to_le_bytes());
    footer[12..16].copy_from_slice(&(jar_name.len() as u32).to_le_bytes());
    footer[16..24].copy_from_slice(PAYLOAD_MAGIC);
    file.write_all(&footer)
        .map_err(|e| format!("write {}: {e}", out.display()))?;
    file.flush()
        .map_err(|e| format!("flush {}: {e}", out.display()))?;
    drop(file);

    let dll_size = fs::metadata(out).map(|meta| meta.len()).unwrap_or(0);
    Ok(PackReport {
        host: host_path,
        output: out.to_path_buf(),
        jar_name,
        jar_size: jar_bytes.len() as u64,
        dll_size,
    })
}

fn absolute(path: &str) -> Result<PathBuf, String> {
    let path = PathBuf::from(path);
    if path.is_absolute() {
        return Ok(path);
    }
    let cwd = env::current_dir().map_err(|e| format!("current dir: {e}"))?;
    Ok(cwd.join(path))
}

fn u16_at(bytes: &[u8], offset: usize) -> Result<u16, String> {
    let slice = bytes
        .get(offset..offset + 2)
        .ok_or_else(|| "unexpected end of class file".to_string())?;
    Ok(u16::from_be_bytes([slice[0], slice[1]]))
}

fn slice(bytes: &[u8], offset: usize, len: usize) -> Result<Vec<u8>, String> {
    bytes
        .get(offset..offset + len)
        .map(|s| s.to_vec())
        .ok_or_else(|| "unexpected end of class file".to_string())
}
