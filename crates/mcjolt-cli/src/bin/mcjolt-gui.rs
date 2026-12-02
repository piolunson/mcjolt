#![windows_subsystem = "windows"]
//! mcjolt-gui — a native window around the same remap core as the CLI.
//!
//! Pure Win32 (user32/comdlg32/gdi32) on purpose: no GUI crate, so it builds with
//! the same MinGW toolchain the rest of the workspace uses, stays a few hundred
//! kilobytes, and needs nothing installed on the target machine.
//!
//! Workflow: pick the mod jar, pick the Tiny v2 mappings (the namespace list is
//! read straight out of the file), confirm the output path, press Konwertuj.
//! The agent row at the bottom loads `mcjolt_agent.dll` into a running JVM.

use std::ffi::c_void;
use std::mem::zeroed;
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};

type Handle = *mut c_void;

// --- styles / messages -----------------------------------------------------

const WS_OVERLAPPEDWINDOW: u32 = 0x00CF_0000;
const WS_CHILD: u32 = 0x4000_0000;
const WS_VISIBLE: u32 = 0x1000_0000;
const WS_BORDER: u32 = 0x0080_0000;
const WS_VSCROLL: u32 = 0x0020_0000;
const WS_TABSTOP: u32 = 0x0001_0000;
const ES_AUTOHSCROLL: u32 = 0x0080;
const ES_MULTILINE: u32 = 0x0004;
const ES_READONLY: u32 = 0x0800;
const ES_AUTOVSCROLL: u32 = 0x0040;
const BS_PUSHBUTTON: u32 = 0x0000;
const BS_DEFPUSHBUTTON: u32 = 0x0001;
const CBS_DROPDOWN: u32 = 0x0002;
const CBS_AUTOHSCROLL: u32 = 0x0040;
const CB_ADDSTRING: u32 = 0x0143;
const CB_RESETCONTENT: u32 = 0x014B;
const CB_SETCURSEL: u32 = 0x014E;
const EM_SETSEL: u32 = 0x00B1;
const EM_REPLACESEL: u32 = 0x00C2;
const WM_SETFONT: u32 = 0x0030;
const WM_GETTEXTLENGTH: u32 = 0x000E;
const WM_COMMAND: u32 = 0x0111;
const WM_DESTROY: u32 = 0x0002;
const GWLP_USERDATA: i32 = -21;
const SW_SHOW: i32 = 5;
const CW_USEDEFAULT: i32 = 0x8000_0000u32 as i32;

const WHITE_BRUSH: i32 = 0;
const DEFAULT_GUI_FONT: i32 = 17;
const IDC_ARROW: usize = 32512;

const OFN_OVERWRITEPROMPT: u32 = 0x0000_0002;
const OFN_NOCHANGEDIR: u32 = 0x0000_0008;
const OFN_PATHMUSTEXIST: u32 = 0x0000_0800;
const OFN_FILEMUSTEXIST: u32 = 0x0000_1000;
const OFN_EXPLORER: u32 = 0x0008_0000;

const FILTER_JAR: &str = "Mody (*.jar)\0*.jar\0Wszystkie pliki (*.*)\0*.*\0\0";
const FILTER_TINY: &str = "Mapowania Tiny v2 (*.tiny;*.txt)\0*.tiny;*.txt\0Wszystkie pliki (*.*)\0*.*\0\0";
const FILTER_JAR_OUT: &str = "Jar (*.jar)\0*.jar\0Wszystkie pliki (*.*)\0*.*\0\0";

// --- win32 ffi -------------------------------------------------------------

#[repr(C)]
struct WndClassW {
    style: u32,
    lpfn_wnd_proc: Option<unsafe extern "system" fn(Handle, u32, usize, isize) -> isize>,
    cb_cls_extra: i32,
    cb_wnd_extra: i32,
    h_instance: Handle,
    h_icon: Handle,
    h_cursor: Handle,
    hbr_background: Handle,
    lpsz_menu_name: *const u16,
    lpsz_class_name: *const u16,
}

#[repr(C)]
struct Point {
    x: i32,
    y: i32,
}

#[repr(C)]
struct Msg {
    hwnd: Handle,
    message: u32,
    w_param: usize,
    l_param: isize,
    time: u32,
    pt: Point,
    l_private: u32,
}

#[repr(C)]
struct OpenFileNameW {
    l_struct_size: u32,
    hwnd_owner: Handle,
    h_instance: Handle,
    lpstr_filter: *const u16,
    lpstr_custom_filter: *mut u16,
    n_max_cust_filter: u32,
    n_filter_index: u32,
    lpstr_file: *mut u16,
    n_max_file: u32,
    lpstr_file_title: *mut u16,
    n_max_file_title: u32,
    lpstr_initial_dir: *const u16,
    lpstr_title: *const u16,
    flags: u32,
    n_file_offset: u16,
    n_file_extension: u16,
    lpstr_def_ext: *const u16,
    l_cust_data: isize,
    lpfn_hook: *mut c_void,
    lp_template_name: *const u16,
    pv_reserved: *mut c_void,
    dw_reserved: u32,
    flags_ex: u32,
}

#[link(name = "kernel32")]
extern "system" {
    fn GetModuleHandleW(name: *const u16) -> Handle;
}

#[link(name = "user32")]
extern "system" {
    fn RegisterClassW(class: *const WndClassW) -> u16;
    fn CreateWindowExW(
        ex_style: u32,
        class: *const u16,
        name: *const u16,
        style: u32,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        parent: Handle,
        menu: Handle,
        instance: Handle,
        param: *mut c_void,
    ) -> Handle;
    fn DefWindowProcW(hwnd: Handle, msg: u32, wp: usize, lp: isize) -> isize;
    fn ShowWindow(hwnd: Handle, cmd: i32) -> i32;
    fn UpdateWindow(hwnd: Handle) -> i32;
    fn GetMessageW(msg: *mut Msg, hwnd: Handle, min: u32, max: u32) -> i32;
    fn TranslateMessage(msg: *const Msg) -> i32;
    fn DispatchMessageW(msg: *const Msg) -> isize;
    fn PostQuitMessage(code: i32);
    fn SetWindowTextW(hwnd: Handle, text: *const u16) -> i32;
    fn GetWindowTextW(hwnd: Handle, buf: *mut u16, max: i32) -> i32;
    fn SendMessageW(hwnd: Handle, msg: u32, wp: usize, lp: isize) -> isize;
    fn SetWindowLongPtrW(hwnd: Handle, index: i32, value: isize) -> isize;
    fn GetWindowLongPtrW(hwnd: Handle, index: i32) -> isize;
    fn LoadCursorW(instance: Handle, name: *const u16) -> Handle;
    fn MessageBoxW(hwnd: Handle, text: *const u16, caption: *const u16, kind: u32) -> i32;
}

#[link(name = "gdi32")]
extern "system" {
    fn GetStockObject(index: i32) -> Handle;
}

#[link(name = "comdlg32")]
extern "system" {
    fn GetOpenFileNameW(ofn: *mut OpenFileNameW) -> i32;
    fn GetSaveFileNameW(ofn: *mut OpenFileNameW) -> i32;
}

// --- helpers ---------------------------------------------------------------

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

fn text_of(hwnd: Handle) -> String {
    unsafe {
        let len = SendMessageW(hwnd, WM_GETTEXTLENGTH, 0, 0);
        if len <= 0 {
            return String::new();
        }
        let mut buf = vec![0u16; len as usize + 1];
        let copied = GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32);
        String::from_utf16_lossy(&buf[..copied.max(0) as usize])
    }
}

fn set_text(hwnd: Handle, text: &str) {
    unsafe {
        let text = wide(text);
        SetWindowTextW(hwnd, text.as_ptr());
    }
}

/// Append to a read-only log control: caret to the end, then replace selection.
fn log_line(hwnd: Handle, text: &str) {
    unsafe {
        let len = SendMessageW(hwnd, WM_GETTEXTLENGTH, 0, 0).max(0) as usize;
        SendMessageW(hwnd, EM_SETSEL, len, len as isize);
        let text = wide(text);
        SendMessageW(hwnd, EM_REPLACESEL, 1, text.as_ptr() as isize);
    }
}

fn error_box(hwnd: Handle, text: &str) {
    unsafe {
        let body = wide(text);
        let caption = wide("mcjolt");
        MessageBoxW(hwnd, body.as_ptr(), caption.as_ptr(), 0x0000_0010);
    }
}

fn default_out(input: &str, ns: &str) -> String {
    let path = Path::new(input);
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "mod".into());
    let suffix = if ns.is_empty() { "mapped" } else { ns };
    let name = format!("{stem}-{suffix}.jar");
    match path.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => dir.join(name).to_string_lossy().to_string(),
        _ => name,
    }
}

fn browse(
    owner: Handle,
    title: &str,
    filter: &str,
    save: bool,
    initial: &str,
    default_ext: &str,
) -> Option<PathBuf> {
    unsafe {
        let mut buffer = vec![0u16; 1024];
        if !initial.is_empty() {
            let filled = wide(initial);
            let n = filled.len().min(buffer.len());
            buffer[..n].copy_from_slice(&filled[..n]);
            let last = buffer.len() - 1;
            buffer[last] = 0;
        }
        let filter_wide: Vec<u16> = filter.encode_utf16().collect();
        let title_wide = wide(title);
        let ext_wide = wide(default_ext);

        let mut ofn: OpenFileNameW = zeroed();
        ofn.l_struct_size = std::mem::size_of::<OpenFileNameW>() as u32;
        ofn.hwnd_owner = owner;
        ofn.lpstr_filter = filter_wide.as_ptr();
        ofn.n_max_cust_filter = 0;
        ofn.n_filter_index = 1;
        ofn.lpstr_file = buffer.as_mut_ptr();
        ofn.n_max_file = buffer.len() as u32;
        ofn.lpstr_title = title_wide.as_ptr();
        ofn.flags = OFN_EXPLORER | OFN_NOCHANGEDIR | OFN_PATHMUSTEXIST;
        ofn.flags |= if save {
            OFN_OVERWRITEPROMPT
        } else {
            OFN_FILEMUSTEXIST
        };
        if save {
            ofn.lpstr_def_ext = ext_wide.as_ptr();
        }

        let ok = if save {
            GetSaveFileNameW(&mut ofn)
        } else {
            GetOpenFileNameW(&mut ofn)
        };
        if ok == 0 {
            return None;
        }

        let end = buffer.iter().position(|c| *c == 0).unwrap_or(buffer.len());
        let text = String::from_utf16_lossy(&buffer[..end]);
        if text.is_empty() {
            None
        } else {
            Some(PathBuf::from(text))
        }
    }
}

// --- window ----------------------------------------------------------------

struct Ui {
    hwnd: Handle,
    input: Handle,
    input_btn: Handle,
    map: Handle,
    map_btn: Handle,
    ns: Handle,
    out: Handle,
    out_btn: Handle,
    go: Handle,
    log: Handle,
    pid: Handle,
    inject: Handle,
    agent_label: Handle,
}

unsafe fn make_control(
    parent: Handle,
    class: &str,
    text: &str,
    style: u32,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    font: Handle,
) -> Handle {
    let class_w = wide(class);
    let text_w = wide(text);
    let hwnd = CreateWindowExW(
        0,
        class_w.as_ptr(),
        text_w.as_ptr(),
        style,
        x,
        y,
        w,
        h,
        parent,
        null_mut(),
        GetModuleHandleW(null()),
        null_mut(),
    );
    if !font.is_null() {
        SendMessageW(hwnd, WM_SETFONT, font as usize, 1);
    }
    hwnd
}

const FIELD_W: i32 = 470;
const BTN_X: i32 = 496;
const BTN_W: i32 = 140;
const ROW_W: i32 = FIELD_W + BTN_W + 8 + 20;

unsafe fn build_window(hwnd: Handle) -> Box<Ui> {
    let font = GetStockObject(DEFAULT_GUI_FONT);
    let label = |text: &str, x: i32, y: i32, w: i32| {
        make_control(hwnd, "STATIC", text, WS_CHILD | WS_VISIBLE, x, y, w, 18, font)
    };
    let edit = |text: &str, x: i32, y: i32, w: i32, h: i32, extra: u32| {
        make_control(
            hwnd,
            "EDIT",
            text,
            WS_CHILD | WS_VISIBLE | WS_BORDER | WS_TABSTOP | extra,
            x,
            y,
            w,
            h,
            font,
        )
    };
    let button = |text: &str, x: i32, y: i32, w: i32, h: i32, extra: u32| {
        make_control(
            hwnd,
            "BUTTON",
            text,
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | BS_PUSHBUTTON | extra,
            x,
            y,
            w,
            h,
            font,
        )
    };

    label("Jar wejściowy (.jar)", 14, 10, 400);
    let input = edit("", 14, 28, FIELD_W, 24, ES_AUTOHSCROLL);
    let input_btn = button("Przeglądaj…", BTN_X, 28, BTN_W, 24, 0);

    label("Mapowania (Tiny v2 .tiny)", 14, 62, 400);
    let map = edit("", 14, 80, FIELD_W, 24, ES_AUTOHSCROLL);
    let map_btn = button("Przeglądaj…", BTN_X, 80, BTN_W, 24, 0);

    label("Namespace docelowy (lista z nagłówka mapowań)", 14, 114, 500);
    let ns = make_control(
        hwnd,
        "COMBOBOX",
        "",
        WS_CHILD | WS_VISIBLE | WS_VSCROLL | WS_TABSTOP | CBS_DROPDOWN | CBS_AUTOHSCROLL,
        14,
        132,
        ROW_W - 20,
        220,
        font,
    );

    label("Jar wyjściowy (.jar)", 14, 166, 400);
    let out = edit("", 14, 184, FIELD_W, 24, ES_AUTOHSCROLL);
    let out_btn = button("Zapisz jako…", BTN_X, 184, BTN_W, 24, 0);

    let go = button("Konwertuj", 14, 220, 180, 34, BS_DEFPUSHBUTTON);

    label("Log", 14, 262, 200);
    let log = edit(
        "",
        14,
        280,
        ROW_W - 20,
        176,
        ES_MULTILINE | ES_READONLY | ES_AUTOVSCROLL | WS_VSCROLL,
    );

    label(
        "Agent JVMTI — wstrzyknięcie do działającej gry (wymaga jcmd z JDK gry)",
        14,
        470,
        ROW_W,
    );
    label("PID:", 14, 494, 34);
    let pid = edit("", 50, 492, 110, 24, ES_AUTOHSCROLL);
    let inject = button("Wstrzyknij agent", 172, 492, 190, 26, 0);
    let agent_label = label("Agent: szukam mcjolt_agent.dll…", 14, 522, ROW_W - 10);

    Box::new(Ui {
        hwnd,
        input,
        input_btn,
        map,
        map_btn,
        ns,
        out,
        out_btn,
        go,
        log,
        pid,
        inject,
        agent_label,
    })
}

unsafe extern "system" fn wnd_proc(hwnd: Handle, msg: u32, wp: usize, lp: isize) -> isize {
    let state = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut Ui;
    match msg {
        WM_COMMAND if !state.is_null() => {
            on_command(&mut *state, wp, lp);
            0
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

unsafe fn on_command(ui: &mut Ui, wp: usize, lp: isize) {
    let code = ((wp >> 16) & 0xFFFF) as u32;
    let control = lp as Handle;

    if code == 0 {
        if control == ui.input_btn {
            if let Some(path) = browse(ui.hwnd, "Wybierz jar moda", FILTER_JAR, false, "", "") {
                let text = path.to_string_lossy().to_string();
                set_text(ui.input, &text);
                let ns = text_of(ui.ns);
                set_text(ui.out, &default_out(&text, &ns));
            }
            return;
        }
        if control == ui.map_btn {
            if let Some(path) = browse(
                ui.hwnd,
                "Wybierz mapowania (Tiny v2)",
                FILTER_TINY,
                false,
                "",
                "",
            ) {
                set_text(ui.map, &path.to_string_lossy());
                load_namespaces(ui, &path);
            }
            return;
        }
        if control == ui.out_btn {
            let initial = text_of(ui.out);
            if let Some(path) = browse(
                ui.hwnd,
                "Zapisz przemapowany jar jako",
                FILTER_JAR_OUT,
                true,
                &initial,
                "jar",
            ) {
                set_text(ui.out, &path.to_string_lossy());
            }
            return;
        }
        if control == ui.go {
            convert(ui);
            return;
        }
        if control == ui.inject {
            inject(ui);
            return;
        }
    }

    // CBN_SELCHANGE: keep the suggested output name in step with the namespace.
    if control == ui.ns && code == 1 {
        let input = text_of(ui.input);
        let ns = text_of(ui.ns);
        if !input.is_empty() && !ns.is_empty() {
            set_text(ui.out, &default_out(&input, &ns));
        }
    }
}

unsafe fn load_namespaces(ui: &mut Ui, path: &Path) {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) => {
            error_box(ui.hwnd, &format!("Nie mogę przeczytać {}:\n{err}", path.display()));
            return;
        }
    };
    match mcjolt::namespaces(&text) {
        Ok(namespaces) => {
            SendMessageW(ui.ns, CB_RESETCONTENT, 0, 0);
            for ns in &namespaces {
                let wide_ns = wide(ns);
                SendMessageW(ui.ns, CB_ADDSTRING, 0, wide_ns.as_ptr() as isize);
            }
            let pick = namespaces.len().saturating_sub(1);
            SendMessageW(ui.ns, CB_SETCURSEL, pick, 0);

            log_line(
                ui.log,
                &format!(
                    "Mapowania: {}\n  namespace'y: {}\n",
                    path.display(),
                    namespaces.join(", ")
                ),
            );

            let input = text_of(ui.input);
            if !input.is_empty() {
                set_text(ui.out, &default_out(&input, &namespaces[pick]));
            }
        }
        Err(err) => error_box(ui.hwnd, &format!("{}: {err}", path.display())),
    }
}

unsafe fn convert(ui: &mut Ui) {
    let input = text_of(ui.input);
    let mappings = text_of(ui.map);
    let ns = text_of(ui.ns);
    let mut out = text_of(ui.out);

    if input.is_empty() || mappings.is_empty() {
        error_box(
            ui.hwnd,
            "Najpierw wybierz jar moda i plik mapowań (.tiny).",
        );
        return;
    }
    if ns.is_empty() {
        error_box(
            ui.hwnd,
            "Wybierz namespace docelowy — na przykład named albo intermediary.",
        );
        return;
    }
    if out.is_empty() {
        out = default_out(&input, &ns);
        set_text(ui.out, &out);
    }
    if out == input {
        error_box(ui.hwnd, "Plik wyjściowy musi być inny niż wejściowy.");
        return;
    }

    log_line(ui.log, "\n--- konwersja ---\n");
    match mcjolt::remap_jar(Path::new(&input), Path::new(&mappings), &ns, Path::new(&out)) {
        Ok(report) => log_line(
            ui.log,
            &format!(
                "mappings : {} -> {} ({} nazw klas)\nclasses  : {} plików .class, {} przepisanych, {} nazw wpisów zmienionych\nwritten  : {}\nGotowe.\n",
                report.source, report.target, report.class_names, report.class_files, report.rewritten, report.renamed, out
            ),
        ),
        Err(err) => {
            log_line(ui.log, &format!("mcjolt: {err}\n"));
            error_box(ui.hwnd, &format!("Konwersja nie powiodła się:\n{err}"));
        }
    }
}

unsafe fn inject(ui: &mut Ui) {
    let pid = text_of(ui.pid);
    if pid.trim().is_empty() {
        error_box(ui.hwnd, "Podaj PID procesu java (jps albo menedżer zadań).");
        return;
    }

    let library = match mcjolt::agent_path() {
        Ok(path) => path,
        Err(err) => {
            log_line(ui.log, &format!("agent: {err}\n"));
            error_box(
                ui.hwnd,
                "Nie znalazłem mcjolt_agent.dll.\nPołóż DLL obok tego exe albo ustaw zmienną MCJOLT_AGENT.",
            );
            return;
        }
    };
    let library_text = library.to_string_lossy().to_string();

    log_line(
        ui.log,
        &format!("attach   : {library_text} -> pid {pid} (jcmd JVMTI.agent_load)\n"),
    );
    match mcjolt::attach(&pid, &library_text, None) {
        Ok(report) => {
            if !report.output.trim().is_empty() {
                log_line(ui.log, &report.output);
            }
            log_line(
                ui.log,
                "attached : Agent_OnAttach zadziałał w docelowej JVM.\n",
            );
        }
        Err(err) => {
            log_line(ui.log, &format!("attach   : {err}\n"));
            error_box(ui.hwnd, &format!("Wstrzyknięcie nie powiodło się:\n{err}"));
        }
    }
}

fn main() {
    unsafe {
        let instance = GetModuleHandleW(null());
        let class_name = wide("McJoltGuiWindow");
        let title = wide("mcjolt — konwerter modów (Tiny v2)");

        let wc = WndClassW {
            style: 0,
            lpfn_wnd_proc: Some(wnd_proc),
            cb_cls_extra: 0,
            cb_wnd_extra: 0,
            h_instance: instance,
            h_icon: null_mut(),
            h_cursor: LoadCursorW(null_mut(), IDC_ARROW as *const u16),
            hbr_background: GetStockObject(WHITE_BRUSH),
            lpsz_menu_name: null(),
            lpsz_class_name: class_name.as_ptr(),
        };
        RegisterClassW(&wc);

        let hwnd = CreateWindowExW(
            0,
            class_name.as_ptr(),
            title.as_ptr(),
            WS_OVERLAPPEDWINDOW | WS_VISIBLE,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            676,
            620,
            null_mut(),
            null_mut(),
            instance,
            null_mut(),
        );
        if hwnd.is_null() {
            return;
        }

        let ui = build_window(hwnd);
        let ui_ptr = Box::into_raw(ui);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, ui_ptr as isize);

        let ui = &mut *ui_ptr;
        log_line(
            ui.log,
            "mcjolt — konwersja moda między przestrzeniami nazw (Tiny v2).\n\
             1) wybierz jar moda  2) wybierz mapowania .tiny  3) namespace  4) Konwertuj\n",
        );
        match mcjolt::agent_path() {
            Ok(path) => set_text(
                ui.agent_label,
                &format!("Agent: {}", path.display()),
            ),
            Err(_) => set_text(
                ui.agent_label,
                "Agent: mcjolt_agent.dll nie leży obok exe (potrzebny tylko do wstrzykiwania)",
            ),
        }

        ShowWindow(hwnd, SW_SHOW);
        UpdateWindow(hwnd);

        let mut msg: Msg = zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}
