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
use std::path::{Path, PathBuf};

use zip::ZipArchive;

const USAGE: &str = "\
mcjolt — inspect, remap and attach to Minecraft mods

USAGE:
  mcjolt inspect <mod.jar>
  mcjolt pack <mod.jar> -o <mod.dll> [--host <stub.dll>]
  mcjolt remap <in.jar> --mappings <map.tiny> --to <namespace> -o <out.jar>
  mcjolt java
  mcjolt jvms
  mcjolt inject [--pid <pid>] [--lib <agent library>] [--mods <mod.jar> ...]
                [--mods-dir <folder>] [--jcmd <path to jcmd>]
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
  Without --pid the single running Java process (or the only Minecraft one) is
  used, and jcmd is taken from the JDK found on this machine. With --mods the
  jars are copied into the instance's mods folder (--gameDir of the process,
  %APPDATA%\\.minecraft\\mods by default) so Fabric/Forge load them next launch.

JAVA / JVMS
  `java` lists the JDKs found here (newest first), `jvms` the running Java
  processes; both are what `inject` picks from when no PID is given.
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
        Some("java") | Some("jdk") => cmd_java(),
        Some("jvms") => cmd_jvms(),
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
        let id = mcjolt::json_string(text, "id").unwrap_or_else(|| "?".into());
        let version = mcjolt::json_string(text, "version").unwrap_or_else(|| "?".into());
        let name = mcjolt::json_string(text, "name").unwrap_or_else(|| "?".into());
        println!("loader    : Fabric/Quilt (fabric.mod.json)");
        println!("mod       : {name} [{id}] {version}");
        let mut mixins = mcjolt::json_string_array(text, "mixins");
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
    let lib = flag(args, "--lib");
    let jcmd = flag(args, "--jcmd");
    let jars = values(args, "--mods");
    let forced_mods_dir = flag(args, "--mods-dir");

    let pid = match flag(args, "--pid") {
        Some(pid) => Some(pid),
        None => auto_pid()?,
    };

    if !jars.is_empty() {
        let mods_dir = install_target(forced_mods_dir, pid.as_deref())?;
        println!("mods dir : {}", mods_dir.display());
        for jar in &jars {
            let report = mcjolt::install_mod(Path::new(jar), &mods_dir)?;
            let info = mcjolt::mod_info(Path::new(jar)).ok();
            match info {
                Some(info) => println!(
                    "  + {} [{}] {} {} ({} mod, {} bytes{})",
                    report.jar_name,
                    info.id,
                    info.version,
                    info.loader,
                    if info.loader == "plain jar" { "not a" } else { "a" },
                    report.bytes,
                    if report.replaced { ", replaced" } else { "" }
                ),
                None => println!(
                    "  + {} -> {} ({} bytes{})",
                    report.jar_name,
                    report.destination.display(),
                    report.bytes,
                    if report.replaced { ", replaced" } else { "" }
                ),
            }
        }
        println!("note     : Fabric/Forge load mods at start-up, so restart the game");
    }

    // With only --mods given there is nothing to attach; otherwise load the agent.
    if lib.is_some() || jars.is_empty() {
        let lib = match lib {
            Some(lib) => lib,
            None => mcjolt::agent_path()?.to_string_lossy().to_string(),
        };
        let pid = pid.ok_or("no running Java process found; start the game or pass --pid")?;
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
    }

    Ok(())
}

/// Which Java process to work on when `--pid` was not given.
fn auto_pid() -> Result<Option<String>, String> {
    let jps = mcjolt::detect_java().map(|install| install.jps);
    let processes = mcjolt::list_java_processes(jps.as_deref());

    if processes.len() == 1 {
        return Ok(Some(processes[0].pid.to_string()));
    }
    if processes.is_empty() {
        return Ok(None);
    }

    // The game itself beats the launcher that started it, which beats anything else.
    let best = processes
        .iter()
        .map(|process| process.game_score())
        .max()
        .unwrap_or(0);
    let candidates: Vec<&mcjolt::JavaProcess> = processes
        .iter()
        .filter(|process| process.game_score() == best)
        .collect();
    if best > 0 && candidates.len() == 1 {
        return Ok(Some(candidates[0].pid.to_string()));
    }

    let listing: Vec<String> = processes
        .iter()
        .map(|process| format!("  {}", process.label()))
        .collect();
    Err(format!(
        "more than one Java process could be the game; pick one with --pid:\n{}",
        listing.join("\n")
    ))
}

/// The mods folder: explicit, else `<gameDir>/mods` of the process, else
/// `%APPDATA%\\.minecraft\\mods`.
fn install_target(explicit: Option<String>, pid: Option<&str>) -> Result<PathBuf, String> {
    if let Some(dir) = explicit {
        return Ok(PathBuf::from(dir));
    }
    let pid = pid.and_then(|pid| pid.trim().parse::<u32>().ok());
    if let Some(pid) = pid {
        if let Some(line) = mcjolt::process_command_line(pid, None) {
            if let Some(dir) = mcjolt::mods_dir_for(&line) {
                return Ok(dir);
            }
        }
    }
    let fallback = mcjolt::default_mods_dir().ok_or_else(|| {
        String::from("could not work out the mods folder; pass --mods-dir <folder>")
    })?;
    eprintln!(
        "note     : pid {} has no readable --gameDir; using the default {}",
        pid.map(|pid| pid.to_string())
            .unwrap_or_else(|| "(none)".into()),
        fallback.display()
    );
    Ok(fallback)
}

fn cmd_java() -> Result<(), String> {
    let installs = mcjolt::find_java_installations();
    if installs.is_empty() {
        println!("no JDK with jcmd found (set JAVA_HOME or put one on PATH)");
        return Ok(());
    }
    for install in &installs {
        println!("{}", install.label());
        println!("            java: {}", install.java.display());
        println!("            jcmd: {}", install.jcmd.display());
    }
    Ok(())
}

fn cmd_jvms() -> Result<(), String> {
    let jps = mcjolt::detect_java().map(|install| install.jps);
    let processes = mcjolt::list_java_processes(jps.as_deref());
    if processes.is_empty() {
        println!("no running Java process found");
        return Ok(());
    }
    for process in &processes {
        let marker = if process.looks_like_game() { "  (game)" } else { "" };
        println!("{}{marker}", process.label());
    }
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

/// Every value after `name` up to the next switch (`--mods a.jar b.jar`).
fn values(args: &[String], name: &str) -> Vec<String> {
    let mut out = Vec::new();
    for (index, arg) in args.iter().enumerate() {
        if arg != name {
            continue;
        }
        for value in args.iter().skip(index + 1) {
            if value.starts_with('-') {
                break;
            }
            out.push(value.clone());
        }
    }
    out
}
