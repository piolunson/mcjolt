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
    attach_ex(pid, lib, None, jcmd)
}

/// `attach` with agent options: everything after the library path on the `jcmd`
/// line reaches `Agent_OnAttach(vm, options, reserved)`.
///
/// `jcmd` comes from the JDK that runs the game; when the caller does not say
/// which one, every JDK found on this machine is tried in turn (newest first)
/// before falling back to plain `jcmd` from `PATH`.
pub fn attach_ex(
    pid: &str,
    lib: &str,
    options: Option<&str>,
    jcmd: Option<&str>,
) -> Result<AttachReport, String> {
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

    let mut tried: Vec<String> = Vec::new();
    let mut said: Option<String> = None;

    for candidate in jcmd_candidates(jcmd) {
        let mut command = Command::new(&candidate);
        command.arg(pid).arg("JVMTI.agent_load").arg(&library);
        if let Some(options) = options.filter(|value| !value.trim().is_empty()) {
            command.arg(options);
        }

        let output = match command.output() {
            Ok(output) => output,
            Err(err) => {
                tried.push(format!("{} ({err})", candidate.display()));
                continue;
            }
        };

        let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
        text.push_str(&String::from_utf8_lossy(&output.stderr));
        if output.status.success() {
            return Ok(AttachReport {
                library,
                jcmd: candidate.display().to_string(),
                output: text,
            });
        }

        tried.push(format!("{} (exited with {})", candidate.display(), output.status));
        if said.is_none() && !text.trim().is_empty() {
            said = Some(text.trim_end().to_string());
        }
    }

    let mut message = format!(
        "could not attach to pid {pid}; tried:\n  {}\n\
         check that the PID is a Java process, that the JDK matches the one running the game \
         and that the agent architecture matches the JVM (64-bit JVM -> 64-bit DLL)",
        tried.join("\n  ")
    );
    if let Some(text) = said {
        message.push_str(&format!("\njcmd said:\n{text}"));
    }
    Err(message)
}

fn jcmd_candidates(explicit: Option<&str>) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    if let Some(path) = explicit {
        push_unique(&mut out, PathBuf::from(path));
    }
    if let Some(path) = env::var_os("JCMD") {
        push_unique(&mut out, PathBuf::from(path));
    }
    for install in find_java_installations() {
        push_unique(&mut out, install.jcmd);
    }
    push_unique(&mut out, PathBuf::from("jcmd"));
    out
}

fn push_unique(out: &mut Vec<PathBuf>, path: PathBuf) {
    if !out.iter().any(|existing| existing == &path) {
        out.push(path);
    }
}

// ---------------------------------------------------------------------------
// Java discovery and running JVMs
// ---------------------------------------------------------------------------

/// One JDK found on this machine, with the tools needed to inspect and attach.
#[derive(Clone, Debug)]
pub struct JavaInstall {
    pub home: PathBuf,
    pub version: String,
    pub java: PathBuf,
    pub jcmd: PathBuf,
    pub jps: PathBuf,
}

impl JavaInstall {
    pub fn label(&self) -> String {
        format!("Java {}  —  {}", self.version, self.home.display())
    }
}

/// One running Java process (`jps -l`, or the task list when jps is missing).
#[derive(Clone, Debug)]
pub struct JavaProcess {
    pub pid: u32,
    /// Main class, jar or `?` when the JVM did not say.
    pub main: String,
}

impl JavaProcess {
    pub fn label(&self) -> String {
        format!("{}  —  {}", self.pid, self.main)
    }

    /// How much this looks like the game itself: `2` for a Minecraft JVM, `1` for
    /// a launcher that runs Java (PrismLauncher, MultiMC, …), `0` otherwise.
    pub fn game_score(&self) -> u8 {
        let main = self.main.to_ascii_lowercase();
        const GAME: [&str; 6] = [
            "knotclient",
            "knotserver",
            "net.minecraft",
            "minecraft",
            "launchwrapper",
            "forge",
        ];
        const LAUNCHER: [&str; 8] = [
            "prismlauncher",
            "multimc",
            "gdlauncher",
            "atlauncher",
            "curseforge",
            "modrinth",
            "bootstraplauncher",
            "technic",
        ];
        if GAME.iter().any(|needle| main.contains(needle)) {
            2
        } else if LAUNCHER.iter().any(|needle| main.contains(needle)) {
            1
        } else {
            0
        }
    }

    /// Whether this is the game or the launcher that started it.
    pub fn looks_like_game(&self) -> bool {
        self.game_score() > 0
    }
}

fn exe_name(base: &str) -> String {
    if cfg!(windows) {
        format!("{base}.exe")
    } else {
        base.to_string()
    }
}

/// Every JDK on this machine that can run `jcmd`, newest first.
pub fn find_java_installations() -> Vec<JavaInstall> {
    let mut homes: Vec<PathBuf> = Vec::new();

    for key in ["MCJOLT_JAVA_HOME", "JAVA_HOME"] {
        if let Some(value) = env::var_os(key) {
            homes.push(PathBuf::from(value));
        }
    }

    // `PATH` entries that contain javac are `<home>/bin` directories.
    if let Some(path) = env::var_os("PATH") {
        for entry in env::split_paths(&path) {
            if entry.join(exe_name("javac")).is_file() {
                homes.push(entry.clone());
                if let Some(parent) = entry.parent() {
                    homes.push(parent.to_path_buf());
                }
            }
        }
    }

    for root in java_install_roots() {
        if let Ok(entries) = fs::read_dir(&root) {
            for entry in entries.flatten() {
                homes.push(entry.path());
            }
        }
    }

    let mut installs: Vec<JavaInstall> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for home in homes {
        let Some(install) = describe_java_home(&home) else {
            continue;
        };
        let key = install.home.to_string_lossy().to_ascii_lowercase();
        if seen.insert(key) {
            installs.push(install);
        }
    }

    installs.sort_by(|left, right| version_key(right).cmp(&version_key(left)));
    installs
}

/// The JDK mcjolt should use by default (newest with `jcmd`).
pub fn detect_java() -> Option<JavaInstall> {
    find_java_installations().into_iter().next()
}

fn java_install_roots() -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = Vec::new();
    let mut bases: Vec<PathBuf> = Vec::new();
    for key in ["ProgramFiles", "ProgramW6432", "ProgramFiles(x86)"] {
        if let Some(value) = env::var_os(key) {
            bases.push(PathBuf::from(value));
        }
    }
    if let Some(value) = env::var_os("LOCALAPPDATA") {
        bases.push(PathBuf::from(value).join("Programs"));
    }

    for base in bases {
        for vendor in [
            "Java",
            "Eclipse Adoptium",
            "AdoptOpenJDK",
            "Microsoft",
            "Zulu",
            "Amazon Corretto",
            "BellSoft",
            "Semeru",
            "Eclipse Foundation",
            "JetBrains",
        ] {
            let root = base.join(vendor);
            if root.is_dir() {
                roots.push(root);
            }
        }
    }
    roots
}

/// Read `<home>/release` for the version, and require `java` + `jcmd`.
fn describe_java_home(candidate: &Path) -> Option<JavaInstall> {
    let home = if candidate.join(exe_name("jcmd")).is_file() {
        candidate.to_path_buf()
    } else if candidate.file_name().is_some_and(|name| name == "bin") {
        candidate.parent()?.to_path_buf()
    } else {
        candidate.to_path_buf()
    };

    let java = home.join("bin").join(exe_name("java"));
    let jcmd = home.join("bin").join(exe_name("jcmd"));
    let jps = home.join("bin").join(exe_name("jps"));
    if !java.is_file() || !jcmd.is_file() {
        return None;
    }

    Some(JavaInstall {
        version: read_java_version(&home, &java),
        home,
        java,
        jcmd,
        jps,
    })
}

fn read_java_version(home: &Path, java: &Path) -> String {
    if let Ok(text) = fs::read_to_string(home.join("release")) {
        if let Some(value) = text
            .lines()
            .find_map(|line| line.strip_prefix("JAVA_VERSION="))
        {
            return value.trim_matches('"').to_string();
        }
    }
    // No `release` file (rare): ask the JVM itself.
    let output = Command::new(java).arg("-version").output();
    let Ok(output) = output else {
        return "?".into();
    };
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    text.split('"').nth(1).unwrap_or("?").to_string()
}

fn version_key(install: &JavaInstall) -> Vec<u32> {
    install
        .version
        .split(|ch: char| !ch.is_ascii_digit())
        .filter(|piece| !piece.is_empty())
        .map(|piece| piece.parse().unwrap_or(0))
        .collect()
}

/// Running Java processes, best effort: `jps -l` first, task list otherwise.
pub fn list_java_processes(jps: Option<&Path>) -> Vec<JavaProcess> {
    let mut processes: Vec<JavaProcess> = Vec::new();

    if let Some(jps) = jps {
        if let Ok(output) = Command::new(jps).arg("-l").output() {
            if output.status.success() {
                for line in String::from_utf8_lossy(&output.stdout).lines() {
                    let mut parts = line.split_whitespace();
                    let Some(pid) = parts.next().and_then(|piece| piece.parse::<u32>().ok()) else {
                        continue;
                    };
                    let main = parts.next().unwrap_or("?").to_string();
                    // `jps` lists itself (`jdk.jcmd/sun.tools.jps.Jps`).
                    if main.to_ascii_lowercase().contains("jps") || main == "--" {
                        continue;
                    }
                    processes.push(JavaProcess { pid, main });
                }
            }
        }
    }

    if processes.is_empty() {
        processes = tasklist_java_processes();
    }

    processes.sort_by_key(|process| process.pid);
    processes
}

fn tasklist_java_processes() -> Vec<JavaProcess> {
    let mut processes: Vec<JavaProcess> = Vec::new();
    for image in ["java.exe", "javaw.exe"] {
        let Ok(output) = Command::new("tasklist")
            .args(["/FI", &format!("IMAGENAME eq {image}"), "/FO", "CSV", "/NH"])
            .output()
        else {
            continue;
        };
        for line in String::from_utf8_lossy(&output.stdout).lines() {
            let fields: Vec<&str> = line.split("\",\"").collect();
            if fields.len() < 2 {
                continue;
            }
            let pid = fields[1].trim_matches('"').trim();
            if let Ok(pid) = pid.parse::<u32>() {
                if processes.iter().all(|existing| existing.pid != pid) {
                    processes.push(JavaProcess {
                        pid,
                        main: format!("({image}, main class unknown)"),
                    });
                }
            }
        }
    }
    processes
}

/// Full command line of a running JVM (`jcmd <pid> VM.command_line`).
pub fn command_line(jcmd: &Path, pid: u32) -> Option<String> {
    let output = Command::new(jcmd)
        .arg(pid.to_string())
        .arg("VM.command_line")
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    // JDK 21 prints a `java_command:` line; some builds use `VM.command_line=`.
    text.lines()
        .find_map(|line| {
            line.strip_prefix("VM.command_line=")
                .or_else(|| line.strip_prefix("java_command:"))
                .map(|rest| rest.trim().to_string())
        })
        .filter(|line| !line.is_empty())
}

/// `command_line` with every jcmd on this machine tried in turn (the JDK that
/// runs the game is not necessarily the newest one installed).
pub fn process_command_line(pid: u32, jcmd: Option<&Path>) -> Option<String> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(path) = jcmd {
        push_unique(&mut candidates, path.to_path_buf());
    }
    for install in find_java_installations() {
        push_unique(&mut candidates, install.jcmd);
    }
    push_unique(&mut candidates, PathBuf::from("jcmd"));

    for candidate in candidates {
        if let Some(line) = command_line(&candidate, pid) {
            return Some(line);
        }
    }
    None
}

/// `--gameDir` from a Minecraft command line (falling back to `-Duser.dir`).
pub fn game_dir_from(command_line: &str) -> Option<PathBuf> {
    let args = split_args(command_line);
    for (index, arg) in args.iter().enumerate() {
        if arg == "--gameDir" {
            if let Some(value) = args.get(index + 1) {
                if !value.is_empty() {
                    return Some(PathBuf::from(value));
                }
            }
        }
    }
    args.iter().find_map(|arg| {
        arg.strip_prefix("-Duser.dir=")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
    })
}

/// `<gameDir>/mods` for a Minecraft command line.
pub fn mods_dir_for(command_line: &str) -> Option<PathBuf> {
    game_dir_from(command_line).map(|dir| dir.join("mods"))
}

/// `%APPDATA%\.minecraft\mods` — where the vanilla/Fabric launcher puts mods.
pub fn default_mods_dir() -> Option<PathBuf> {
    env::var_os("APPDATA").map(|base| PathBuf::from(base).join(".minecraft").join("mods"))
}

fn split_args(line: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    for ch in line.chars() {
        match quote {
            Some(open) if ch == open => quote = None,
            Some(_) => current.push(ch),
            None if ch == '"' || ch == '\'' => quote = Some(ch),
            None if ch.is_whitespace() => {
                if !current.is_empty() {
                    out.push(std::mem::take(&mut current));
                }
            }
            None => current.push(ch),
        }
    }
    if !current.is_empty() {
        out.push(current);
    }
    out
}

// ---------------------------------------------------------------------------
// installing mods into a mods folder
// ---------------------------------------------------------------------------

/// What a jar says about itself (`fabric.mod.json` / `mods.toml`).
pub struct ModInfo {
    pub id: String,
    pub name: String,
    pub version: String,
    /// `fabric`, `forge/neoforge` or `plain jar`.
    pub loader: String,
    pub size: u64,
}

pub fn mod_info(jar: &Path) -> Result<ModInfo, String> {
    let size = fs::metadata(jar)
        .map_err(|e| format!("stat {}: {e}", jar.display()))?
        .len();
    let file = File::open(jar).map_err(|e| format!("open {}: {e}", jar.display()))?;
    let mut archive =
        ZipArchive::new(file).map_err(|e| format!("read jar {}: {e}", jar.display()))?;

    let mut info = ModInfo {
        id: "?".into(),
        name: "?".into(),
        version: "?".into(),
        loader: "plain jar".into(),
        size,
    };

    for i in 0..archive.len() {
        let mut entry = archive.by_index(i).map_err(|e| format!("entry {i}: {e}"))?;
        let name = entry.name().to_string();
        match name.as_str() {
            "fabric.mod.json" => {
                let mut text = String::new();
                if entry.read_to_string(&mut text).is_ok() {
                    info.loader = "fabric".into();
                    info.id = json_string(&text, "id").unwrap_or_else(|| "?".into());
                    info.name = json_string(&text, "name").unwrap_or_else(|| info.id.clone());
                    info.version = json_string(&text, "version").unwrap_or_else(|| "?".into());
                }
            }
            "META-INF/mods.toml" | "META-INF/neoforge.mods.toml" => {
                info.loader = "forge/neoforge".into();
                if info.id == "?" {
                    let mut text = String::new();
                    if entry.read_to_string(&mut text).is_ok() {
                        info.id = toml_value(&text, "modId").unwrap_or_else(|| info.id.clone());
                        info.name = toml_value(&text, "displayName").unwrap_or_else(|| info.name.clone());
                        info.version = toml_value(&text, "version").unwrap_or_else(|| info.version.clone());
                    }
                }
            }
            _ => {}
        }
    }

    Ok(info)
}

fn toml_value(text: &str, key: &str) -> Option<String> {
    text.lines().find_map(|line| {
        let line = line.trim();
        let rest = line.strip_prefix(key)?.trim_start();
        let rest = rest.strip_prefix('=')?.trim();
        let value = rest.trim_matches('"').trim_matches('\'');
        if value.is_empty() || value == "[$]{file.jarVersion}" {
            None
        } else {
            Some(value.to_string())
        }
    })
}

/// Result of copying one jar into a mods folder.
pub struct InstallReport {
    pub jar_name: String,
    pub destination: PathBuf,
    pub bytes: u64,
    /// An older file of the same name was already there.
    pub replaced: bool,
}

/// Copy `jar` into `mods_dir`, creating the folder when needed.
pub fn install_mod(jar: &Path, mods_dir: &Path) -> Result<InstallReport, String> {
    let jar_name = jar
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .ok_or_else(|| format!("{} has no file name", jar.display()))?;
    if !jar_name.to_ascii_lowercase().ends_with(".jar") {
        return Err(format!("{jar_name} is not a .jar file"));
    }

    let mut head = [0u8; 2];
    {
        let mut file = File::open(jar).map_err(|e| format!("open {}: {e}", jar.display()))?;
        file.read_exact(&mut head)
            .map_err(|e| format!("read {}: {e}", jar.display()))?;
    }
    if &head != b"PK" {
        return Err(format!("{jar_name} is not a jar/zip file (no PK header)"));
    }

    fs::create_dir_all(mods_dir)
        .map_err(|e| format!("create {}: {e}", mods_dir.display()))?;
    let destination = mods_dir.join(&jar_name);
    let replaced = destination.is_file();
    fs::copy(jar, &destination)
        .map_err(|e| format!("copy to {}: {e}", destination.display()))?;
    let bytes = fs::metadata(&destination).map(|meta| meta.len()).unwrap_or(0);

    Ok(InstallReport {
        jar_name,
        destination,
        bytes,
        replaced,
    })
}

/// First string value of a `"key": "value"` pair. Deliberately tiny: mod
/// metadata is read for a summary, not validated as JSON.
pub fn json_string(text: &str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\"");
    let start = text.find(&needle)? + needle.len();
    let rest = text[start..].trim_start();
    let rest = rest.strip_prefix(':')?.trim_start();
    let rest = rest.strip_prefix('"')?;
    let end = rest.find('"')?;
    Some(rest[..end].to_string())
}

/// Every string of a `"key": [ "a", "b" ]` array.
pub fn json_string_array(text: &str, key: &str) -> Vec<String> {
    let needle = format!("\"{key}\"");
    let Some(start) = text.find(&needle) else {
        return Vec::new();
    };
    let Some(open) = text[start..].find('[') else {
        return Vec::new();
    };
    let from = start + open;
    let Some(close) = text[from..].find(']') else {
        return Vec::new();
    };
    text[from + 1..from + close]
        .split(',')
        .filter_map(|piece| {
            let piece = piece.trim().strip_prefix('"')?;
            let end = piece.find('"')?;
            Some(piece[..end].to_string())
        })
        .collect()
}

/// Path of the built agent library, looked up next to the exe and in `target/`.
pub fn agent_path() -> Result<PathBuf, String> {
    if let Some(path) = env::var_os("MCJOLT_AGENT") {
        return Ok(PathBuf::from(path));
    }
    find_beside(agent_file_name()).map_err(|_| {
        format!(
            "{} not found; put it next to the exe (dist/) or set MCJOLT_AGENT. \
             Rebuild it with `cargo build --release -p mcjolt-agent`",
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
            "{} not found; put it next to the exe (both live in dist/), pick it in the window \
             or set MCJOLT_HOST. Rebuild it with `cargo build --release -p mcjolt-jarhost`",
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
            current.join("dist").join(file_name),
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
