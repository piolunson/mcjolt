#![windows_subsystem = "windows"]
//! mcjolt-gui — one window, two converters.
//!
//! * **Jar → DLL** — embeds a mod jar in a native 64-bit DLL (`mcjolt pack`).
//! * **Remap namespaces** — rewrites a jar between Tiny v2 namespaces (`mcjolt remap`).
//!
//! Pure Win32 (user32/comdlg32/gdi32) on purpose: no GUI crate, so it builds with
//! the same MinGW toolchain the rest of the workspace uses, stays around a
//! megabyte, and needs nothing installed on the target machine.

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
const BS_GROUPBOX: u32 = 0x0007;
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
const WM_CTLCOLORSTATIC: u32 = 0x0138;
const GWLP_USERDATA: i32 = -21;
const SW_SHOW: i32 = 5;
const CW_USEDEFAULT: i32 = 0x8000_0000u32 as i32;

const WHITE_BRUSH: i32 = 0;
const IDC_ARROW: usize = 32512;
const TRANSPARENT: i32 = 1;
const TEXT_COLOR: u32 = 0x0028_2828; // COLORREF is 0x00BBGGRR

const OFN_OVERWRITEPROMPT: u32 = 0x0000_0002;
const OFN_NOCHANGEDIR: u32 = 0x0000_0008;
const OFN_PATHMUSTEXIST: u32 = 0x0000_0800;
const OFN_FILEMUSTEXIST: u32 = 0x0000_1000;
const OFN_EXPLORER: u32 = 0x0008_0000;

const FILTER_JAR: &str = "Mod jars (*.jar)\0*.jar\0All files (*.*)\0*.*\0\0";
const FILTER_TINY: &str = "Tiny v2 mappings (*.tiny;*.txt)\0*.tiny;*.txt\0All files (*.*)\0*.*\0\0";
const FILTER_DLL: &str = "Native DLL (*.dll)\0*.dll\0All files (*.*)\0*.*\0\0";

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
struct LogFontW {
    height: i32,
    width: i32,
    escapement: i32,
    orientation: i32,
    weight: i32,
    italic: u8,
    underline: u8,
    strike_out: u8,
    char_set: u8,
    out_precision: u8,
    clip_precision: u8,
    quality: u8,
    pitch_and_family: u8,
    face_name: [u16; 32],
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
    fn CreateFontIndirectW(font: *const LogFontW) -> Handle;
    fn SetBkMode(hdc: Handle, mode: i32) -> i32;
    fn SetTextColor(hdc: Handle, color: u32) -> u32;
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

fn with_suffix(input: &str, suffix: &str, ext: &str) -> String {
    let path = Path::new(input);
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "mod".into());
    let name = format!("{stem}{suffix}.{ext}");
    match path.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => dir.join(name).to_string_lossy().to_string(),
        _ => name,
    }
}

fn default_dll(input: &str) -> String {
    with_suffix(input, "", "dll")
}

fn default_remap(input: &str, ns: &str) -> String {
    let suffix = if ns.is_empty() {
        "-mapped".to_string()
    } else {
        format!("-{ns}")
    };
    with_suffix(input, &suffix, "jar")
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

unsafe fn make_font(height: i32, weight: i32) -> Handle {
    let mut lf: LogFontW = zeroed();
    lf.height = height;
    lf.weight = weight;
    lf.char_set = 1; // DEFAULT_CHARSET
    lf.quality = 5; // CLEARTYPE_QUALITY
    let face = wide("Segoe UI");
    for (slot, ch) in lf.face_name.iter_mut().zip(face.iter()) {
        *slot = *ch;
    }
    CreateFontIndirectW(&lf)
}

// --- window ----------------------------------------------------------------

struct Ui {
    hwnd: Handle,
    // jar -> dll card
    jar_in: Handle,
    jar_in_btn: Handle,
    dll_out: Handle,
    dll_out_btn: Handle,
    build: Handle,
    // remap card
    r_jar: Handle,
    r_jar_btn: Handle,
    r_map: Handle,
    r_map_btn: Handle,
    ns: Handle,
    r_out: Handle,
    r_out_btn: Handle,
    remap: Handle,
    // shared
    log: Handle,
    pid: Handle,
    attach: Handle,
    agent_label: Handle,
}

unsafe fn control(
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

const CARD_H: i32 = 330;
const CARD_TOP: i32 = 80;
const LEFT_X: i32 = 12;
const RIGHT_X: i32 = 496;
const INNER: i32 = 14;
const FIELD_W: i32 = 330;
const ROW_BTN_OFF: i32 = 14 + 330 + 8;
const ROW_BTN_W: i32 = 100;
const LOG_W: i32 = 964;

unsafe fn build_window(hwnd: Handle) -> Box<Ui> {
    let title_font = make_font(-34, 700);
    let heading_font = make_font(-20, 700);
    let body_font = make_font(-16, 400);
    let hint_font = make_font(-14, 400);

    let label = |text: &str, x: i32, y: i32, w: i32, font: Handle| {
        control(hwnd, "STATIC", text, WS_CHILD | WS_VISIBLE, x, y, w, 20, font)
    };
    let edit = |text: &str, x: i32, y: i32, w: i32, h: i32, extra: u32| {
        control(
            hwnd,
            "EDIT",
            text,
            WS_CHILD | WS_VISIBLE | WS_BORDER | WS_TABSTOP | extra,
            x,
            y,
            w,
            h,
            body_font,
        )
    };
    let button = |text: &str, x: i32, y: i32, w: i32, h: i32, extra: u32| {
        control(
            hwnd,
            "BUTTON",
            text,
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | BS_PUSHBUTTON | extra,
            x,
            y,
            w,
            h,
            body_font,
        )
    };
    let card = |text: &str, x: i32| {
        control(
            hwnd,
            "BUTTON",
            text,
            WS_CHILD | WS_VISIBLE | BS_GROUPBOX,
            x,
            CARD_TOP,
            476,
            CARD_H,
            heading_font,
        )
    };

    label("mcjolt", 16, 8, 400, title_font);
    label(
        "Two converters: pack a jar into a native DLL, or remap it between namespaces.",
        18,
        52,
        900,
        hint_font,
    );

    // ---- card 1: jar -> dll ----
    card("1.  Jar  →  DLL", LEFT_X);
    let lx = LEFT_X + INNER;
    label("Mod jar (.jar)", lx, 104, 400, body_font);
    let jar_in = edit("", lx, 124, FIELD_W, 24, ES_AUTOHSCROLL);
    let jar_in_btn = button("Browse…", LEFT_X + ROW_BTN_OFF, 124, ROW_BTN_W, 24, 0);
    label("Output DLL", lx, 172, 400, body_font);
    let dll_out = edit("", lx, 192, FIELD_W, 24, ES_AUTOHSCROLL);
    let dll_out_btn = button("Save as…", LEFT_X + ROW_BTN_OFF, 192, ROW_BTN_W, 24, 0);
    let build = button("Build DLL", lx, 232, 170, 32, BS_DEFPUSHBUTTON);
    label(
        "The jar is embedded in a 64-bit DLL that exports mcjolt_payload_*.",
        lx,
        280,
        440,
        hint_font,
    );
    label(
        "It is a container, not a JVM: it does not run the mod by itself.",
        lx,
        300,
        440,
        hint_font,
    );

    // ---- card 2: remap ----
    card("2.  Remap namespaces (Tiny v2)", RIGHT_X);
    let rx = RIGHT_X + INNER;
    label("Mod jar (.jar)", rx, 104, 400, body_font);
    let r_jar = edit("", rx, 124, FIELD_W, 24, ES_AUTOHSCROLL);
    let r_jar_btn = button("Browse…", RIGHT_X + ROW_BTN_OFF, 124, ROW_BTN_W, 24, 0);
    label("Mappings (.tiny)", rx, 156, 400, body_font);
    let r_map = edit("", rx, 176, FIELD_W, 24, ES_AUTOHSCROLL);
    let r_map_btn = button("Browse…", RIGHT_X + ROW_BTN_OFF, 176, ROW_BTN_W, 24, 0);
    label("Target namespace", rx, 208, 400, body_font);
    let ns = control(
        hwnd,
        "COMBOBOX",
        "",
        WS_CHILD | WS_VISIBLE | WS_VSCROLL | WS_TABSTOP | CBS_DROPDOWN | CBS_AUTOHSCROLL,
        rx,
        228,
        FIELD_W,
        170,
        body_font,
    );
    label("Output jar", rx, 258, 400, body_font);
    let r_out = edit("", rx, 278, FIELD_W, 24, ES_AUTOHSCROLL);
    let r_out_btn = button("Save as…", RIGHT_X + ROW_BTN_OFF, 278, ROW_BTN_W, 24, 0);
    let remap = button("Remap jar", rx, 318, 170, 32, 0);

    // ---- shared log + agent ----
    label("Log", 16, 420, 200, heading_font);
    let log = edit(
        "",
        12,
        442,
        LOG_W,
        134,
        ES_MULTILINE | ES_READONLY | ES_AUTOVSCROLL | WS_VSCROLL,
    );
    label("Attach agent", 16, 582, 200, heading_font);
    label("PID", 18, 612, 26, body_font);
    let pid = edit("", 48, 608, 110, 24, ES_AUTOHSCROLL);
    let attach = button("Attach agent", 168, 607, 150, 26, 0);
    let agent_label = label("Agent: looking for mcjolt_agent.dll…", 332, 612, 640, hint_font);

    Box::new(Ui {
        hwnd,
        jar_in,
        jar_in_btn,
        dll_out,
        dll_out_btn,
        build,
        r_jar,
        r_jar_btn,
        r_map,
        r_map_btn,
        ns,
        r_out,
        r_out_btn,
        remap,
        log,
        pid,
        attach,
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
        WM_CTLCOLORSTATIC => {
            let hdc = wp as Handle;
            SetBkMode(hdc, TRANSPARENT);
            SetTextColor(hdc, TEXT_COLOR);
            GetStockObject(WHITE_BRUSH) as isize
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
        if control == ui.jar_in_btn {
            if let Some(path) = browse(
                ui.hwnd,
                "Select the mod jar",
                FILTER_JAR,
                false,
                "",
                "",
            ) {
                let text = path.to_string_lossy().to_string();
                set_text(ui.jar_in, &text);
                set_text(ui.dll_out, &default_dll(&text));
            }
            return;
        }
        if control == ui.dll_out_btn {
            let initial = text_of(ui.dll_out);
            if let Some(path) = browse(
                ui.hwnd,
                "Save the DLL as",
                FILTER_DLL,
                true,
                &initial,
                "dll",
            ) {
                set_text(ui.dll_out, &path.to_string_lossy());
            }
            return;
        }
        if control == ui.build {
            build_dll(ui);
            return;
        }
        if control == ui.r_jar_btn {
            if let Some(path) = browse(
                ui.hwnd,
                "Select the mod jar",
                FILTER_JAR,
                false,
                "",
                "",
            ) {
                let text = path.to_string_lossy().to_string();
                set_text(ui.r_jar, &text);
                let ns = text_of(ui.ns);
                set_text(ui.r_out, &default_remap(&text, &ns));
            }
            return;
        }
        if control == ui.r_map_btn {
            if let Some(path) = browse(
                ui.hwnd,
                "Select Tiny v2 mappings",
                FILTER_TINY,
                false,
                "",
                "",
            ) {
                set_text(ui.r_map, &path.to_string_lossy());
                load_namespaces(ui, &path);
            }
            return;
        }
        if control == ui.r_out_btn {
            let initial = text_of(ui.r_out);
            if let Some(path) = browse(
                ui.hwnd,
                "Save the remapped jar as",
                FILTER_JAR,
                true,
                &initial,
                "jar",
            ) {
                set_text(ui.r_out, &path.to_string_lossy());
            }
            return;
        }
        if control == ui.remap {
            remap_jar(ui);
            return;
        }
        if control == ui.attach {
            attach_agent(ui);
            return;
        }
    }

    // CBN_SELCHANGE: keep the suggested output name in step with the namespace.
    if control == ui.ns && code == 1 {
        let input = text_of(ui.r_jar);
        let ns = text_of(ui.ns);
        if !input.is_empty() && !ns.is_empty() {
            set_text(ui.r_out, &default_remap(&input, &ns));
        }
    }
}

unsafe fn load_namespaces(ui: &mut Ui, path: &Path) {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) => {
            error_box(
                ui.hwnd,
                &format!("Cannot read {}:\n{err}", path.display()),
            );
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
                    "Mappings: {}\n  namespaces: {}\n",
                    path.display(),
                    namespaces.join(", ")
                ),
            );

            let input = text_of(ui.r_jar);
            if !input.is_empty() {
                set_text(ui.r_out, &default_remap(&input, &namespaces[pick]));
            }
        }
        Err(err) => error_box(ui.hwnd, &format!("{}: {err}", path.display())),
    }
}

unsafe fn build_dll(ui: &mut Ui) {
    let input = text_of(ui.jar_in);
    let mut out = text_of(ui.dll_out);

    if input.is_empty() {
        error_box(ui.hwnd, "Pick the mod jar first.");
        return;
    }
    if out.is_empty() {
        out = default_dll(&input);
        set_text(ui.dll_out, &out);
    }

    log_line(ui.log, "\n--- jar -> dll ---\n");
    log_line(ui.log, &format!("jar      : {input}\n"));
    match mcjolt::pack_jar(Path::new(&input), Path::new(&out), None) {
        Ok(report) => log_line(
            ui.log,
            &format!(
                "host     : {}\nembedded : {} ({} bytes)\nwritten  : {} ({} bytes)\nexports  : mcjolt_payload_size, mcjolt_payload_ptr, mcjolt_extract_wide, mcjolt_extract_beside\nDone.\n",
                report.host.display(),
                report.jar_name,
                report.jar_size,
                report.output.display(),
                report.dll_size
            ),
        ),
        Err(err) => {
            log_line(ui.log, &format!("mcjolt: {err}\n"));
            error_box(ui.hwnd, &format!("Could not build the DLL:\n{err}"));
        }
    }
}

unsafe fn remap_jar(ui: &mut Ui) {
    let input = text_of(ui.r_jar);
    let mappings = text_of(ui.r_map);
    let ns = text_of(ui.ns);
    let mut out = text_of(ui.r_out);

    if input.is_empty() || mappings.is_empty() {
        error_box(ui.hwnd, "Pick the mod jar and the .tiny mappings first.");
        return;
    }
    if ns.is_empty() {
        error_box(
            ui.hwnd,
            "Pick a target namespace (named, intermediary, …).",
        );
        return;
    }
    if out.is_empty() {
        out = default_remap(&input, &ns);
        set_text(ui.r_out, &out);
    }
    if out == input {
        error_box(ui.hwnd, "Output jar must be a different file than the input.");
        return;
    }

    log_line(ui.log, "\n--- remap ---\n");
    match mcjolt::remap_jar(Path::new(&input), Path::new(&mappings), &ns, Path::new(&out)) {
        Ok(report) => log_line(
            ui.log,
            &format!(
                "mappings : {} -> {} ({} class names)\nclasses  : {} class files, {} rewritten, {} entry names renamed\nwritten  : {}\nDone.\n",
                report.source, report.target, report.class_names, report.class_files, report.rewritten, report.renamed, out
            ),
        ),
        Err(err) => {
            log_line(ui.log, &format!("mcjolt: {err}\n"));
            error_box(ui.hwnd, &format!("Remapping failed:\n{err}"));
        }
    }
}

unsafe fn attach_agent(ui: &mut Ui) {
    let pid = text_of(ui.pid);
    if pid.trim().is_empty() {
        error_box(ui.hwnd, "Enter the java process PID (jps or Task Manager).");
        return;
    }

    let library = match mcjolt::agent_path() {
        Ok(path) => path,
        Err(err) => {
            log_line(ui.log, &format!("agent: {err}\n"));
            error_box(
                ui.hwnd,
                "mcjolt_agent.dll was not found.\nPut the DLL next to this exe or set MCJOLT_AGENT.",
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
            log_line(ui.log, "attached : Agent_OnAttach ran inside the target JVM.\n");
        }
        Err(err) => {
            log_line(ui.log, &format!("attach   : {err}\n"));
            error_box(ui.hwnd, &format!("Attach failed:\n{err}"));
        }
    }
}

fn main() {
    unsafe {
        let instance = GetModuleHandleW(null());
        let class_name = wide("McJoltGuiWindow");
        let title = wide("mcjolt — mod tooling");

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
            1000,
            700,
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
            "mcjolt — two converters in one window.\n\
             1) Jar -> DLL: pick a mod jar, then Build DLL.\n\
             2) Remap: pick the jar and a .tiny mappings file, choose the namespace, Remap jar.\n",
        );
        match mcjolt::agent_path() {
            Ok(path) => set_text(ui.agent_label, &format!("Agent: {}", path.display())),
            Err(_) => set_text(
                ui.agent_label,
                "Agent: mcjolt_agent.dll not next to the exe (only needed for attach)",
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
