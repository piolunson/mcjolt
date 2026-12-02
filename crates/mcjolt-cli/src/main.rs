//! mcjolt — command line tool for Minecraft mod work that stays inside the JVM's
//! own rules:
//!
//! * `inspect <jar>`      — what is inside a mod jar (classes, natives, metadata)
//! * `remap <jar>`        — rewrite a jar from one mapping namespace to another
//!                          (Tiny v2), i.e. "convert" a mod between
//!                          intermediary / Yarn / Mojmap / official names
//! * `inject --pid --lib` — load a JVMTI agent into an already running JVM
//!                          through `jcmd <pid> JVMTI.agent_load`
//! * `agent-path`         — print the path of the built agent library
//!
//! See docs/RESEARCH.md for why the attach path (and not a Windows
//! CreateRemoteThread injection) is the one that exists here.

use std::collections::{HashMap, HashSet};
use std::env;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

const USAGE: &str = "\
mcjolt — inspect, remap and attach to Minecraft mods

USAGE:
  mcjolt inspect <mod.jar>
  mcjolt remap <in.jar> --mappings <map.tiny> --to <namespace> -o <out.jar>
  mcjolt inject --pid <pid> --lib <agent library> [--jcmd <path to jcmd>]
  mcjolt agent-path

REMAPPING
  <map.tiny> is a Tiny v2 file (tiny\\t2\\t0\\t<ns>\\t<ns>...). The first namespace
  is the source, --to picks the target column. Class entry names and every class
  reference inside the constant pool are rewritten; string constants are left
  alone. Fabric/Quilt/Forge loaders are not converted into each other.

INJECTING
  Only the JVM's own attach route is used: jcmd <pid> JVMTI.agent_load <abs path>.
  The agent must match the JVM's architecture (64-bit JVM -> 64-bit library).
";

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    let result = match args.first().map(|s| s.as_str()) {
        None => {
            print!("{USAGE}");
            std::process::exit(2);
        }
        Some("-h") | Some("--help") | Some("help") => {
            print!("{USAGE}");
            return;
        }
        Some("inspect") => cmd_inspect(&args[1..]),
        Some("remap") => cmd_remap(&args[1..]),
        Some("inject") => cmd_inject(&args[1..]),
        Some("agent-path") => cmd_agent_path(),
        Some(other) => Err(format!("unknown command {other:?} (try --help)")),
    };

    if let Err(err) = result {
        eprintln!("mcjolt: {err}");
        std::process::exit(1);
    }
}

// ---------------------------------------------------------------------------
// inspect
// ---------------------------------------------------------------------------

fn cmd_inspect(args: &[String]) -> Result<(), String> {
    let path = match args.iter().find(|a| !a.starts_with('-')) {
        Some(p) => p.clone(),
        None => return Err("usage: mcjolt inspect <mod.jar>".into()),
    };

    let file = File::open(&path).map_err(|e| format!("open {path}: {e}"))?;
    let mut archive = ZipArchive::new(file).map_err(|e| format!("read jar {path}: {e}"))?;

    let mut entries = 0usize;
    let mut classes = 0usize;
    let mut natives: Vec<String> = Vec::new();
    let mut mixin_configs: Vec<String> = Vec::new();
    let mut access_wideners: Vec<String> = Vec::new();
    let mut fabric: Option<String> = None;
    let mut forge_toml = false;

    for i in 0..archive.len() {
        let mut entry = archive.by_index(i).map_err(|e| format!("entry {i}: {e}"))?;
        let name = entry.name().to_string();
        entries += 1;

        if name.ends_with(".class") {
            classes += 1;
        }
        if name.ends_with(".dll") || name.ends_with(".so") || name.ends_with(".dylib") {
            natives.push(name.clone());
        }
        if name.ends_with(".mixins.json") {
            mixin_configs.push(name.clone());
        }
        if name.ends_with(".accesswidener") {
            access_wideners.push(name.clone());
        }
        if name == "fabric.mod.json" {
            let mut text = String::new();
            entry
                .read_to_string(&mut text)
                .map_err(|e| format!("read {name}: {e}"))?;
            fabric = Some(text);
        }
        if name == "META-INF/mods.toml" || name == "META-INF/neoforge.mods.toml" {
            forge_toml = true;
        }
    }

    println!("jar       : {path}");
    println!("entries   : {entries}");
    println!("classes   : {classes}");
    println!("natives   : {}", natives.len());
    for name in natives.iter().take(8) {
        println!("            {name}");
    }

    if let Some(text) = &fabric {
        let id = json_string(text, "id").unwrap_or_else(|| "?".into());
        let version = json_string(text, "version").unwrap_or_else(|| "?".into());
        let name = json_string(text, "name").unwrap_or_else(|| "?".into());
        println!("loader    : Fabric/Quilt (fabric.mod.json)");
        println!("mod       : {name} [{id}] {version}");
        let mut mixins = json_string_array(text, "mixins");
        mixins.sort();
        if !mixins.is_empty() {
            println!("mixins    : {}", mixins.join(", "));
        }
    } else if forge_toml {
        println!("loader    : Forge/NeoForge (META-INF/mods.toml)");
    } else {
        println!("loader    : no fabric.mod.json / mods.toml found");
    }

    if !mixin_configs.is_empty() {
        mixin_configs.sort();
        println!("mixin cfg : {} file(s)", mixin_configs.len());
        for name in mixin_configs.iter().take(8) {
            println!("            {name}");
        }
    }
    if !access_wideners.is_empty() {
        println!("accesswid : {}", access_wideners.join(", "));
    }

    Ok(())
}

/// First string value of a top-level-ish `"key": "value"` pair. Deliberately
/// tiny: mod metadata is read for a summary, not validated as JSON.
fn json_string(text: &str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\"");
    let start = text.find(&needle)? + needle.len();
    let rest = text[start..].trim_start();
    let rest = rest.strip_prefix(':')?.trim_start();
    let rest = rest.strip_prefix('"')?;
    let end = rest.find('"')?;
    Some(rest[..end].to_string())
}

fn json_string_array(text: &str, key: &str) -> Vec<String> {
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
    let body = &text[from + 1..from + close];
    body.split(',')
        .filter_map(|piece| {
            let piece = piece.trim();
            let piece = piece.strip_prefix('"')?;
            let end = piece.find('"')?;
            Some(piece[..end].to_string())
        })
        .collect()
}

// ---------------------------------------------------------------------------
// remap
// ---------------------------------------------------------------------------

struct Mappings {
    source: String,
    target: String,
    classes: HashMap<String, String>,
}

fn cmd_remap(args: &[String]) -> Result<(), String> {
    let input = match args.iter().find(|a| !a.starts_with('-')) {
        Some(p) => p.clone(),
        None => {
            return Err(
                "usage: mcjolt remap <in.jar> --mappings <map.tiny> --to <ns> -o <out.jar>".into(),
            )
        }
    };
    let mappings_path =
        flag(args, "--mappings").ok_or("missing --mappings <file.tiny>")?;
    let to = flag(args, "--to").ok_or("missing --to <namespace>")?;
    let out = flag(args, "-o")
        .or_else(|| flag(args, "--out"))
        .ok_or("missing -o <out.jar>")?;

    if input == out {
        return Err("input and output jar must be different files".into());
    }

    let text = fs::read_to_string(&mappings_path)
        .map_err(|e| format!("read {mappings_path}: {e}"))?;
    let mapping = parse_tiny(&text, &to)?;

    let file = File::open(&input).map_err(|e| format!("open {input}: {e}"))?;
    let mut archive = ZipArchive::new(file).map_err(|e| format!("read jar {input}: {e}"))?;

    let out_file = File::create(&out).map_err(|e| format!("create {out}: {e}"))?;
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

    writer.finish().map_err(|e| format!("finish {out}: {e}"))?;

    println!(
        "mappings : {} -> {} ({} class names)",
        mapping.source,
        mapping.target,
        mapping.classes.len()
    );
    println!("classes  : {classes} class files, {rewritten} rewritten, {renamed} entry names renamed");
    println!("written  : {out}");
    Ok(())
}

fn parse_tiny(text: &str, target_ns: &str) -> Result<Mappings, String> {
    let mut lines = text.lines();
    let header = lines.next().ok_or("mappings file is empty")?;
    let columns: Vec<&str> = header.split('\t').collect();
    if columns.len() < 4 || columns[0] != "tiny" || columns[1] != "2" {
        return Err("expected a Tiny v2 header: tiny<TAB>2<TAB>0<TAB><ns>...".into());
    }
    let namespaces: Vec<&str> = columns[3..].to_vec();
    let target_index = namespaces
        .iter()
        .position(|ns| *ns == target_ns)
        .ok_or_else(|| {
            format!(
                "namespace {target_ns:?} is not in the mapping header ({})",
                namespaces.join(", ")
            )
        })?;
    let source = namespaces[0].to_string();

    let mut classes = HashMap::new();
    for line in lines {
        if !line.starts_with("c\t") {
            continue;
        }
        let parts: Vec<&str> = line.split('\t').collect();
        if parts.len() < 1 + namespaces.len() {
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

// ---------------------------------------------------------------------------
// inject / agent-path
// ---------------------------------------------------------------------------

fn cmd_inject(args: &[String]) -> Result<(), String> {
    let pid = flag(args, "--pid").ok_or("missing --pid <java process id>")?;
    let lib = flag(args, "--lib").ok_or("missing --lib <agent library>")?;

    let lib_path = absolute(&lib)?;
    if !lib_path.is_file() {
        return Err(format!("agent library not found: {}", lib_path.display()));
    }

    let jcmd = flag(args, "--jcmd")
        .or_else(|| env::var("JCMD").ok())
        .unwrap_or_else(|| "jcmd".to_string());

    println!(
        "attach   : {} -> pid {pid} (via {jcmd} JVMTI.agent_load)",
        lib_path.display()
    );

    let output = Command::new(&jcmd)
        .arg(&pid)
        .arg("JVMTI.agent_load")
        .arg(&lib_path)
        .output()
        .map_err(|e| format!("run {jcmd}: {e} (is a JDK on PATH, or pass --jcmd?)"))?;

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    if !stdout.trim().is_empty() {
        print!("{stdout}");
    }
    if !stderr.trim().is_empty() {
        eprint!("{stderr}");
    }

    if !output.status.success() {
        return Err(format!(
            "{jcmd} exited with {}; check that the PID is a Java process, that jcmd comes from the same JDK \
             as the game, and that the agent architecture matches the JVM",
            output.status
        ));
    }

    println!("attached : Agent_OnAttach ran inside the target JVM");
    Ok(())
}

fn cmd_agent_path() -> Result<(), String> {
    if let Some(path) = env::var_os("MCJOLT_AGENT") {
        println!("{}", PathBuf::from(path).display());
        return Ok(());
    }

    let exe = env::current_exe().map_err(|e| format!("current exe: {e}"))?;
    let file_name = agent_file_name();
    let mut dir = exe.parent().map(Path::to_path_buf);

    while let Some(current) = dir {
        let candidates = [
            current.join(file_name),
            current.join("target").join("release").join(file_name),
            current.join("target").join("debug").join(file_name),
        ];
        for candidate in candidates {
            if candidate.is_file() {
                println!("{}", candidate.display());
                return Ok(());
            }
        }
        dir = current.parent().map(Path::to_path_buf);
    }

    Err(format!(
        "{file_name} not found; build it with `cargo build --release -p mcjolt-agent`"
    ))
}

fn agent_file_name() -> &'static str {
    if cfg!(windows) {
        "mcjolt_agent.dll"
    } else if cfg!(target_os = "macos") {
        "libmcjolt_agent.dylib"
    } else {
        "libmcjolt_agent.so"
    }
}

fn absolute(path: &str) -> Result<PathBuf, String> {
    let path = PathBuf::from(path);
    if path.is_absolute() {
        return Ok(path);
    }
    let cwd = env::current_dir().map_err(|e| format!("current dir: {e}"))?;
    Ok(cwd.join(path))
}

// ---------------------------------------------------------------------------
// small helpers
// ---------------------------------------------------------------------------

fn flag(args: &[String], name: &str) -> Option<String> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1))
        .cloned()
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
