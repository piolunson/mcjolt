#![windows_subsystem = "windows"]
//! mcjolt-gui — one window: two converters and an injector that finds the game
//! by itself.
//!
//! * **Jar → DLL** — embeds a mod jar in a native 64-bit DLL (`mcjolt pack`).
//! * **Remap namespaces** — rewrites a jar between Tiny v2 namespaces.
//! * **Inject** — finds the JDKs and running Java processes on this machine,
//!   loads a chosen `*.dll` into the game (`jcmd <pid> JVMTI.agent_load`) and
//!   copies the picked mod jars (Sodium, Mod Menu, Fabric API, …) into the
//!   instance's `mods` folder that the process command line points at.
//!
//! Pure Win32 (user32/comdlg32/gdi32) on purpose: no GUI crate, so it builds with
//! the same MinGW toolchain the rest of the workspace uses, stays around a
//! megabyte, and needs nothing installed on the target machine.

use std::ffi::c_void;
use std::mem::zeroed;
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};

use mcjolt::{JavaInstall, JavaProcess};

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
const CBS_DROPDOWNLIST: u32 = 0x0003;
const CBS_AUTOHSCROLL: u32 = 0x0040;
const LBS_NOTIFY: u32 = 0x0001;
const LBS_NOINTEGRALHEIGHT: u32 = 0x0100;
const CB_ADDSTRING: u32 = 0x0143;
const CB_RESETCONTENT: u32 = 0x014B;
const CB_SETCURSEL: u32 = 0x014E;
const CB_GETCURSEL: u32 = 0x0147;
const LB_ADDSTRING: u32 = 0x0180;
const LB_RESETCONTENT: u32 = 0x0184;
const LB_GETCOUNT: u32 = 0x018B;
const LB_GETTEXT: u32 = 0x0189;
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
const OFN_ALLOWMULTISELECT: u32 = 0x0000_0200;
const OFN_PATHMUSTEXIST: u32 = 0x0000_0800;
const OFN_FILEMUSTEXIST: u32 = 0x0000_1000;
const OFN_EXPLORER: u32 = 0x0008_0000;

const FILTER_JAR: &str = "Mod jars (*.jar)\0*.jar\0All files (*.*)\0*.*\0\0";
const FILTER_TINY: &str =
    "Tiny v2 mappings (*.tiny;*.txt)\0*.tiny;*.txt\0All files (*.*)\0*.*\0\0";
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

#[repr(C)]
struct BrowseInfoW {
    hwnd_owner: Handle,
    pidl_root: *mut c_void,
    display_name: *mut u16,
    title: *const u16,
    flags: u32,
    callback: *mut c_void,
    param: isize,
    image: i32,
}

#[link(name = "shell32")]
extern "system" {
    fn SHBrowseForFolderW(info: *mut BrowseInfoW) -> *mut c_void;
    fn SHGetPathFromIDListW(pidl: *const c_void, path: *mut u16) -> i32;
}

#[link(name = "ole32")]
extern "system" {
    fn CoTaskMemFree(block: *mut c_void);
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

unsafe fn run_dialog(owner: Handle, ofn: &mut OpenFileNameW, save: bool) -> bool {
    ofn.l_struct_size = std::mem::size_of::<OpenFileNameW>() as u32;
    ofn.hwnd_owner = owner;
    if save {
        GetSaveFileNameW(ofn) != 0
    } else {
        GetOpenFileNameW(ofn) != 0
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

        if !run_dialog(owner, &mut ofn, save) {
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

/// Open dialog with multi-selection: one dialog that returns several jars, so
/// Sodium + Mod Menu + Fabric API can be picked in a single go.
fn browse_many(owner: Handle, title: &str, filter: &str) -> Vec<PathBuf> {
    unsafe {
        let mut buffer = vec![0u16; 64 * 1024];
        let filter_wide: Vec<u16> = filter.encode_utf16().collect();
        let title_wide = wide(title);

        let mut ofn: OpenFileNameW = zeroed();
        ofn.lpstr_filter = filter_wide.as_ptr();
        ofn.n_filter_index = 1;
        ofn.lpstr_file = buffer.as_mut_ptr();
        ofn.n_max_file = buffer.len() as u32;
        ofn.lpstr_title = title_wide.as_ptr();
        ofn.flags = OFN_EXPLORER
            | OFN_NOCHANGEDIR
            | OFN_PATHMUSTEXIST
            | OFN_FILEMUSTEXIST
            | OFN_ALLOWMULTISELECT;

        if !run_dialog(owner, &mut ofn, false) {
            return Vec::new();
        }

        let mut parts: Vec<String> = Vec::new();
        let mut start = 0usize;
        for i in 0..buffer.len() {
            if buffer[i] != 0 {
                continue;
            }
            if i == start {
                break;
            }
            parts.push(String::from_utf16_lossy(&buffer[start..i]));
            start = i + 1;
        }

        if parts.len() <= 1 {
            return parts.into_iter().map(PathBuf::from).collect();
        }
        let dir = PathBuf::from(parts.remove(0));
        parts.into_iter().map(|name| dir.join(name)).collect()
    }
}

/// Folder picker (`SHBrowseForFolder`) — the mods folder is a directory, not a
/// file, so the file dialog is the wrong tool.
fn pick_folder(owner: Handle, title: &str) -> Option<PathBuf> {
    unsafe {
        const BIF_RETURNONLYFSDIRS: u32 = 0x0000_0001;
        const BIF_EDITBOX: u32 = 0x0000_0010;
        const BIF_NEWDIALOGSTYLE: u32 = 0x0000_0040;

        let title_wide = wide(title);
        let mut display = vec![0u16; 260];
        let mut info: BrowseInfoW = zeroed();
        info.hwnd_owner = owner;
        info.display_name = display.as_mut_ptr();
        info.title = title_wide.as_ptr();
        info.flags = BIF_RETURNONLYFSDIRS | BIF_EDITBOX | BIF_NEWDIALOGSTYLE;

        let pidl = SHBrowseForFolderW(&mut info);
        if pidl.is_null() {
            return None;
        }
        let mut path = vec![0u16; 1024];
        let ok = SHGetPathFromIDListW(pidl, path.as_mut_ptr());
        CoTaskMemFree(pidl);
        if ok == 0 {
            return None;
        }
        let end = path.iter().position(|ch| *ch == 0).unwrap_or(path.len());
        if end == 0 {
            None
        } else {
            Some(PathBuf::from(String::from_utf16_lossy(&path[..end])))
        }
    }
}

fn list_items(hwnd: Handle) -> Vec<String> {
    unsafe {
        let count = SendMessageW(hwnd, LB_GETCOUNT, 0, 0).max(0) as usize;
        let mut items = Vec::with_capacity(count);
        for index in 0..count {
            let mut buf = vec![0u16; 1024];
            let len = SendMessageW(hwnd, LB_GETTEXT, index, buf.as_mut_ptr() as isize);
            if len > 0 {
                items.push(String::from_utf16_lossy(&buf[..len as usize]));
            }
        }
        items
    }
}

unsafe fn list_add(hwnd: Handle, text: &str) {
    let text = wide(text);
    SendMessageW(hwnd, LB_ADDSTRING, 0, text.as_ptr() as isize);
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
    // log
    log: Handle,
    // injector card
    java_combo: Handle,
    java_btn: Handle,
    proc_combo: Handle,
    proc_btn: Handle,
    agent_dll: Handle,
    agent_btn: Handle,
    mods_dir: Handle,
    mods_btn: Handle,
    jar_list: Handle,
    add_jars: Handle,
    clear_jars: Handle,
    inject_mods: Handle,
    attach: Handle,
    _notes: Handle,
    // state
    javas: Vec<JavaInstall>,
    processes: Vec<JavaProcess>,
    host_override: Option<PathBuf>,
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

const CARD_H: i32 = 300;
const CARD_TOP: i32 = 80;
const LEFT_X: i32 = 12;
const RIGHT_X: i32 = 496;
const INNER: i32 = 14;
const FIELD_W: i32 = 330;
const ROW_BTN_OFF: i32 = 14 + 330 + 8;
const ROW_BTN_W: i32 = 100;
const LOG_W: i32 = 964;
const INJ_TOP: i32 = 536;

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
    let card = |text: &str, x: i32, w: i32| {
        control(
            hwnd,
            "BUTTON",
            text,
            WS_CHILD | WS_VISIBLE | BS_GROUPBOX,
            x,
            CARD_TOP,
            w,
            CARD_H,
            heading_font,
        )
    };

    label("mcjolt", 16, 8, 400, title_font);
    label(
        "Two converters and an injector: pack a jar into a DLL, remap namespaces, or push mods into a running game.",
        18,
        52,
        980,
        hint_font,
    );

    // ---- card 1: jar -> dll ----
    card("1.  Jar  →  DLL", LEFT_X, 476);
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
        276,
        440,
        hint_font,
    );
    label(
        "It is a container, not a JVM: it does not run the mod by itself.",
        lx,
        296,
        440,
        hint_font,
    );

    // ---- card 2: remap ----
    card("2.  Remap namespaces (Tiny v2)", RIGHT_X, 476);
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
        WS_CHILD | WS_VISIBLE | WS_VSCROLL | WS_TABSTOP | CBS_DROPDOWNLIST | CBS_AUTOHSCROLL,
        rx,
        228,
        FIELD_W,
        200,
        body_font,
    );
    label("Output jar", rx, 258, 400, body_font);
    let r_out = edit("", rx, 278, FIELD_W, 24, ES_AUTOHSCROLL);
    let r_out_btn = button("Save as…", RIGHT_X + ROW_BTN_OFF, 278, ROW_BTN_W, 24, 0);
    let remap = button("Remap jar", rx, 318, 170, 32, 0);

    // ---- log ----
    label("Log", 16, 392, 200, heading_font);
    let log = edit(
        "",
        12,
        412,
        LOG_W,
        110,
        ES_MULTILINE | ES_READONLY | ES_AUTOVSCROLL | WS_VSCROLL,
    );

    // ---- card 3: injector ----
    control(
        hwnd,
        "BUTTON",
        "3.  Inject into the running game",
        WS_CHILD | WS_VISIBLE | BS_GROUPBOX,
        12,
        INJ_TOP,
        980,
        278,
        heading_font,
    );
    label("Java", 24, 560, 50, body_font);
    let java_combo = control(
        hwnd,
        "COMBOBOX",
        "",
        WS_CHILD | WS_VISIBLE | WS_VSCROLL | WS_TABSTOP | CBS_DROPDOWNLIST | CBS_AUTOHSCROLL,
        80,
        556,
        400,
        240,
        body_font,
    );
    let java_btn = button("Refresh", 490, 556, 84, 24, 0);

    label("Process", 24, 594, 54, body_font);
    let proc_combo = control(
        hwnd,
        "COMBOBOX",
        "",
        WS_CHILD | WS_VISIBLE | WS_VSCROLL | WS_TABSTOP | CBS_DROPDOWNLIST | CBS_AUTOHSCROLL,
        80,
        590,
        400,
        240,
        body_font,
    );
    let proc_btn = button("Refresh", 490, 590, 84, 24, 0);

    label("Agent DLL", 24, 628, 58, body_font);
    let agent_dll = edit("", 80, 624, 400, 24, ES_AUTOHSCROLL);
    let agent_btn = button("Browse…", 490, 624, 84, 24, 0);

    label("Mods folder", 24, 662, 70, body_font);
    let mods_dir = edit("", 80, 658, 400, 24, ES_AUTOHSCROLL);
    let mods_btn = button("Browse…", 490, 658, 84, 24, 0);

    label("Mod jars", 24, 692, 52, body_font);
    let jar_list = control(
        hwnd,
        "LISTBOX",
        "",
        WS_CHILD
            | WS_VISIBLE
            | WS_BORDER
            | WS_VSCROLL
            | WS_TABSTOP
            | LBS_NOTIFY
            | LBS_NOINTEGRALHEIGHT,
        80,
        686,
        400,
        64,
        body_font,
    );
    let add_jars = button("Add jars…", 490, 686, 110, 26, 0);
    let clear_jars = button("Clear list", 490, 716, 110, 26, 0);

    let inject_mods = button("Inject mods", 80, 758, 150, 30, BS_DEFPUSHBUTTON);
    let attach = button("Attach agent", 240, 758, 150, 30, 0);
    label(
        "Java and the JVMs are detected on start; no PID typing.",
        400,
        764,
        280,
        hint_font,
    );

    let notes = edit(
        "Mods (Sodium, Mod Menu, Fabric API, …) are copied into the instance's mods folder; Fabric loads them on the next start, so restart the game after injecting.\r\n\
         Attach agent loads the chosen DLL into the running JVM with jcmd JVMTI.agent_load — the JVM's own route, no process memory hacking.\r\n\
         Mods folder is read from the game's --gameDir; %APPDATA%\\.minecraft\\mods otherwise.",
        700,
        556,
        280,
        240,
        ES_MULTILINE | ES_READONLY | ES_AUTOVSCROLL | WS_VSCROLL,
    );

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
        java_combo,
        java_btn,
        proc_combo,
        proc_btn,
        agent_dll,
        agent_btn,
        mods_dir,
        mods_btn,
        jar_list,
        add_jars,
        clear_jars,
        inject_mods,
        attach,
        _notes: notes,
        javas: Vec::new(),
        processes: Vec::new(),
        host_override: None,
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

    // CBN_SELCHANGE: a different process means a different instance folder.
    if code == 1 {
        if control == ui.proc_combo {
            autofill_mods(ui);
        } else if control == ui.ns {
            let input = text_of(ui.r_jar);
            let ns = text_of(ui.ns);
            if !input.is_empty() && !ns.is_empty() {
                set_text(ui.r_out, &default_remap(&input, &ns));
            }
        }
        return;
    }

    if code != 0 {
        return;
    }

    if control == ui.jar_in_btn {
        if let Some(path) = browse(ui.hwnd, "Select the mod jar", FILTER_JAR, false, "", "") {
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
        if let Some(path) = browse(ui.hwnd, "Select the mod jar", FILTER_JAR, false, "", "") {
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
    if control == ui.java_btn {
        refresh_java(ui);
        refresh_processes(ui);
        return;
    }
    if control == ui.proc_btn {
        refresh_processes(ui);
        return;
    }
    if control == ui.agent_btn {
        let initial = text_of(ui.agent_dll);
        if let Some(path) = browse(
            ui.hwnd,
            "Pick the DLL to load into the game (mcjolt_agent.dll, or any JVMTI agent)",
            FILTER_DLL,
            false,
            &initial,
            "",
        ) {
            set_text(ui.agent_dll, &path.to_string_lossy());
        }
        return;
    }
    if control == ui.mods_btn {
        if let Some(dir) = pick_folder(ui.hwnd, "Pick the instance's mods folder") {
            set_text(ui.mods_dir, &dir.to_string_lossy());
        }
        return;
    }
    if control == ui.add_jars {
        let picks = browse_many(
            ui.hwnd,
            "Pick the mod jars to inject (Ctrl/Shift for several: Sodium, Mod Menu, Fabric API…)",
            FILTER_JAR,
        );
        for path in picks {
            let text = path.to_string_lossy().to_string();
            if !list_items(ui.jar_list).iter().any(|item| item == &text) {
                list_add(ui.jar_list, &text);
            }
        }
        return;
    }
    if control == ui.clear_jars {
        SendMessageW(ui.jar_list, LB_RESETCONTENT, 0, 0);
        return;
    }
    if control == ui.inject_mods {
        inject_mods(ui);
        return;
    }
    if control == ui.attach {
        attach_agent(ui);
        return;
    }
}

unsafe fn refresh_java(ui: &mut Ui) {
    ui.javas = mcjolt::find_java_installations();
    SendMessageW(ui.java_combo, CB_RESETCONTENT, 0, 0);
    for install in &ui.javas {
        let text = wide(&install.label());
        SendMessageW(ui.java_combo, CB_ADDSTRING, 0, text.as_ptr() as isize);
    }
    if ui.javas.is_empty() {
        log_line(
            ui.log,
            "java    : no JDK with jcmd found (set JAVA_HOME, or install a JDK)\n",
        );
        return;
    }
    SendMessageW(ui.java_combo, CB_SETCURSEL, 0, 0);
    log_line(
        ui.log,
        &format!(
            "java    : {} ({}), {} JDK(s) found\n",
            ui.javas[0].version,
            ui.javas[0].home.display(),
            ui.javas.len()
        ),
    );

    if text_of(ui.agent_dll).trim().is_empty() {
        if let Ok(path) = mcjolt::agent_path() {
            set_text(ui.agent_dll, &path.to_string_lossy());
        }
    }
}

unsafe fn refresh_processes(ui: &mut Ui) {
    let jps = ui.javas.first().map(|install| install.jps.clone());
    ui.processes = mcjolt::list_java_processes(jps.as_deref());
    SendMessageW(ui.proc_combo, CB_RESETCONTENT, 0, 0);

    for process in &ui.processes {
        let text = wide(&process.label());
        SendMessageW(ui.proc_combo, CB_ADDSTRING, 0, text.as_ptr() as isize);
    }

    if ui.processes.is_empty() {
        log_line(
            ui.log,
            "jvms    : no running Java process found — start the game, then Refresh\n",
        );
        return;
    }

    let pick = ui
        .processes
        .iter()
        .position(|process| process.looks_like_game())
        .unwrap_or(0);
    SendMessageW(ui.proc_combo, CB_SETCURSEL, pick, 0);
    log_line(
        ui.log,
        &format!(
            "jvms    : {} running, pid {} selected\n",
            ui.processes.len(),
            ui.processes[pick].pid
        ),
    );
    autofill_mods(ui);
}

unsafe fn selected_pid(ui: &Ui) -> Option<u32> {
    let text = text_of(ui.proc_combo);
    let digits: String = text.chars().take_while(|ch| ch.is_ascii_digit()).collect();
    if let Ok(pid) = digits.parse::<u32>() {
        return Some(pid);
    }
    if ui.processes.len() == 1 {
        return Some(ui.processes[0].pid);
    }
    None
}

unsafe fn selected_jcmd(ui: &Ui) -> Option<PathBuf> {
    let index = SendMessageW(ui.java_combo, CB_GETCURSEL, 0, 0);
    if index >= 0 {
        if let Some(install) = ui.javas.get(index as usize) {
            return Some(install.jcmd.clone());
        }
    }
    ui.javas.first().map(|install| install.jcmd.clone())
}

/// Read `--gameDir` of the selected process and point the mods folder at it.
unsafe fn autofill_mods(ui: &mut Ui) {
    let Some(pid) = selected_pid(ui) else {
        return;
    };
    let jcmd = selected_jcmd(ui);
    let Some(line) = mcjolt::process_command_line(pid, jcmd.as_deref()) else {
        return;
    };
    if let Some(mods) = mcjolt::mods_dir_for(&line) {
        set_text(ui.mods_dir, &mods.to_string_lossy());
        log_line(
            ui.log,
            &format!("process : pid {pid} -> mods {}\n", mods.display()),
        );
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

    let mut host = ui.host_override.clone();
    let mut attempt = mcjolt::pack_jar(Path::new(&input), Path::new(&out), host.as_deref());

    // The stub can go missing (cleaned dist/, antivirus, a copied exe): ask for
    // it instead of just failing.
    if let Err(err) = &attempt {
        if err.contains("payload host") || err.contains("mcjolt_payload_host") {
            log_line(ui.log, &format!("host     : {err}\n"));
            if let Some(path) = browse(
                ui.hwnd,
                "Locate mcjolt_payload_host.dll (the stub the jar is appended to)",
                FILTER_DLL,
                false,
                "",
                "",
            ) {
                ui.host_override = Some(path.clone());
                host = Some(path);
                attempt = mcjolt::pack_jar(Path::new(&input), Path::new(&out), host.as_deref());
            }
        }
    }

    match attempt {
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

unsafe fn inject_mods(ui: &mut Ui) {
    let jars = list_items(ui.jar_list);
    if jars.is_empty() {
        error_box(
            ui.hwnd,
            "Add the jars to inject first (Add jars…).\nSodium, Mod Menu, Fabric API — pick them in one go with Ctrl/Shift.",
        );
        return;
    }

    let mut dir = text_of(ui.mods_dir);
    if dir.trim().is_empty() {
        autofill_mods(ui);
        dir = text_of(ui.mods_dir);
    }
    if dir.trim().is_empty() {
        if let Some(fallback) = mcjolt::default_mods_dir() {
            let text = fallback.to_string_lossy().to_string();
            set_text(ui.mods_dir, &text);
            dir = text;
        }
    }
    if dir.trim().is_empty() {
        error_box(
            ui.hwnd,
            "Pick the mods folder (Browse…) or select the running game first.",
        );
        return;
    }

    log_line(ui.log, "\n--- inject mods ---\n");
    log_line(ui.log, &format!("mods dir : {dir}\n"));

    let mut installed = 0usize;
    for jar in &jars {
        let path = PathBuf::from(jar.as_str());
        match mcjolt::install_mod(&path, Path::new(&dir)) {
            Ok(report) => {
                installed += 1;
                let extra = if report.replaced { ", replaced" } else { "" };
                match mcjolt::mod_info(&path) {
                    Ok(info) => log_line(
                        ui.log,
                        &format!(
                            "  + {} [{}] {} — {} mod, {} bytes{extra}\n",
                            report.jar_name,
                            info.id,
                            info.version,
                            info.loader,
                            report.bytes
                        ),
                    ),
                    Err(_) => log_line(
                        ui.log,
                        &format!("  + {} — {} bytes{extra}\n", report.jar_name, report.bytes),
                    ),
                }
            }
            Err(err) => log_line(ui.log, &format!("  ! {jar}: {err}\n")),
        }
    }

    if installed == 0 {
        error_box(ui.hwnd, "No jar could be installed — see the log.");
        return;
    }
    log_line(
        ui.log,
        &format!(
            "Done: {installed} jar(s) in the mods folder.\nFabric loads mods at start-up — restart the game to see them.\n"
        ),
    );
}

unsafe fn attach_agent(ui: &mut Ui) {
    let mut library = text_of(ui.agent_dll);
    if library.trim().is_empty() {
        match mcjolt::agent_path() {
            Ok(path) => {
                library = path.to_string_lossy().to_string();
                set_text(ui.agent_dll, &library);
            }
            Err(err) => {
                log_line(ui.log, &format!("agent   : {err}\n"));
                if let Some(path) = browse(
                    ui.hwnd,
                    "Pick the DLL to load into the game",
                    FILTER_DLL,
                    false,
                    "",
                    "",
                ) {
                    library = path.to_string_lossy().to_string();
                    set_text(ui.agent_dll, &library);
                } else {
                    return;
                }
            }
        }
    }

    let Some(pid) = selected_pid(ui) else {
        error_box(
            ui.hwnd,
            "No Java process selected.\nStart the game and press Refresh, or pick one from the Process list.",
        );
        return;
    };
    let pid = pid.to_string();
    let jcmd = selected_jcmd(ui);
    let jcmd_text = jcmd.as_deref().map(|path| path.to_string_lossy().to_string());

    log_line(
        ui.log,
        &format!("attach   : {library} -> pid {pid} (jcmd JVMTI.agent_load)\n"),
    );
    match mcjolt::attach(pid.as_str(), &library, jcmd_text.as_deref()) {
        Ok(report) => {
            if !report.output.trim().is_empty() {
                log_line(ui.log, &report.output);
            }
            log_line(
                ui.log,
                &format!(
                    "attached : Agent_OnAttach ran inside pid {pid} (via {})\n",
                    report.jcmd
                ),
            );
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
            1040,
            900,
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
            "mcjolt — converters and injector.\n\
             1) Jar -> DLL: pick a mod jar, then Build DLL.\n\
             2) Remap: pick the jar and a .tiny mappings file, choose the namespace, Remap jar.\n\
             3) Inject: Java and the running JVMs are detected below; add mod jars and Inject mods,\n\
                or pick a DLL and Attach agent.\n",
        );

        refresh_java(ui);
        refresh_processes(ui);

        if text_of(ui.mods_dir).trim().is_empty() {
            if let Some(dir) = mcjolt::default_mods_dir() {
                set_text(ui.mods_dir, &dir.to_string_lossy());
            }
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
