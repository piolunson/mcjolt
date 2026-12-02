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
//! The same remap core also ships as a windowed app, `mcjolt-gui.exe`, for people
//! who would rather click than type (see src/bin/mcjolt-gui.rs).
//!
//! See docs/RESEARCH.md for why the attach path (and not a Windows
//! CreateRemoteThread injection) is the one that exists here.

use std::env;
use std::fs::File;
use std::io::Read;
use std::path::Path;

use zip::ZipArchive;

const USAGE: &str = "\
mcjolt — inspect, remap and attach to Minecraft mods

USAGE:
  mcjolt inspect <mod.jar>
  mcjolt pack <mod.jar> -o <mod.dll> [--host <stub.dll>]
  mcjolt remap <in.jar> --mappings <map.tiny> --to <namespace> -o <out.jar>
  mcjolt inject --pid <pid> --lib <agent library> [--jcmd <path to jcmd>]
  mcjolt agent-path

GUI
  Double-click mcjolt-gui.exe (it sits next to mcjolt.exe) for both converters in
  one window: jar -> DLL, and Tiny v2 namespace remapping.

PACKING (jar -> DLL)
  Writes a normal 64-bit DLL: the stub mcjolt_payload_host.dll with the jar and a
  footer appended. LoadLibrary + GetProcAddress expose mcjolt_abi_version,
  mcjolt_payload_size, mcjolt_payload_ptr, mcjolt_payload_name,
  mcjolt_extract_wide and mcjolt_extract_beside, so native code can read the jar or
  write it back out. The DLL is not a JVM and does not run the jar by itself.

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
            println!("Uruchomione bez argumentów — to okno zniknie od razu.");
            println!("Konwersja w okienku: mcjolt-gui.exe (leży obok mcjolt.exe).");
            pause_at_prompt();
            std::process::exit(2);
        }
        Some("-h") | Some("--help") | Some("help") => {
            print!("{USAGE}");
            return;
        }
        Some("inspect") => cmd_inspect(&args[1..]),
        Some("pack") | Some("jar2dll") => cmd_pack(&args[1..]),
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

/// Keep the console open when the exe was double-clicked, so the usage text stays
/// readable instead of flashing for half a second.
fn pause_at_prompt() {
    use std::io::Write;
    eprintln!("\nNaciśnij Enter, aby zamknąć...");
    let _ = std::io::stdout().flush();
    let mut line = String::new();
    let _ = std::io::stdin().read_line(&mut line);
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
// pack (jar -> DLL)
// ---------------------------------------------------------------------------

fn cmd_pack(args: &[String]) -> Result<(), String> {
    let input = match args.iter().find(|a| !a.starts_with('-')) {
        Some(p) => p.clone(),
        None => return Err("usage: mcjolt pack <mod.jar> -o <mod.dll>".into()),
    };
    let out = flag(args, "-o")
        .or_else(|| flag(args, "--out"))
        .ok_or("missing -o <mod.dll>")?;
    let host = flag(args, "--host");

    let report = mcjolt::pack_jar(
        Path::new(&input),
        Path::new(&out),
        host.as_deref().map(Path::new),
    )?;

    println!("host     : {}", report.host.display());
    println!(
        "jar      : {} ({} bytes embedded as {})",
        input, report.jar_size, report.jar_name
    );
    println!(
        "written  : {} ({} bytes)",
        report.output.display(),
        report.dll_size
    );
    println!("exports  : mcjolt_payload_size, mcjolt_payload_ptr, mcjolt_extract_wide, mcjolt_extract_beside");
    Ok(())
}

// ---------------------------------------------------------------------------
// remap
// ---------------------------------------------------------------------------

fn cmd_remap(args: &[String]) -> Result<(), String> {
    let input = match args.iter().find(|a| !a.starts_with('-')) {
        Some(p) => p.clone(),
        None => {
            return Err(
                "usage: mcjolt remap <in.jar> --mappings <map.tiny> --to <ns> -o <out.jar>".into(),
            )
        }
    };
    let mappings_path = flag(args, "--mappings").ok_or("missing --mappings <file.tiny>")?;
    let to = flag(args, "--to").ok_or("missing --to <namespace>")?;
    let out = flag(args, "-o")
        .or_else(|| flag(args, "--out"))
        .ok_or("missing -o <out.jar>")?;

    let report = mcjolt::remap_jar(Path::new(&input), Path::new(&mappings_path), &to, Path::new(&out))?;

    println!(
        "mappings : {} -> {} ({} class names)",
        report.source, report.target, report.class_names
    );
    println!(
        "classes  : {} class files, {} rewritten, {} entry names renamed",
        report.class_files, report.rewritten, report.renamed
    );
    println!("written  : {out}");
    Ok(())
}

// ---------------------------------------------------------------------------
// inject / agent-path
// ---------------------------------------------------------------------------

fn cmd_inject(args: &[String]) -> Result<(), String> {
    let pid = flag(args, "--pid").ok_or("missing --pid <java process id>")?;
    let lib = flag(args, "--lib").ok_or("missing --lib <agent library>")?;
    let jcmd = flag(args, "--jcmd");

    let report = mcjolt::attach(&pid, &lib, jcmd.as_deref())?;

    println!(
        "attach   : {} -> pid {pid} (via {} JVMTI.agent_load)",
        report.library.display(),
        report.jcmd
    );
    if !report.output.trim().is_empty() {
        print!("{}", report.output);
    }
    println!("attached : Agent_OnAttach ran inside the target JVM");
    Ok(())
}

fn cmd_agent_path() -> Result<(), String> {
    let path = mcjolt::agent_path()?;
    println!("{}", path.display());
    Ok(())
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
