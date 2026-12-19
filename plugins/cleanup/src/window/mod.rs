//! Janela "Espaço em disco", no estilo do WizTree, dentro do processo do plugin.
//!
//! Roda numa thread própria com o laço de mensagens do Win32. Conversa com o laço do plugin
//! pelo `Env` (estado compartilhado + canal) e recebe avisos por `PostMessage`.
//!
//! - **Topo:** unidade, "Verificar", andamento e o espaço da unidade.
//! - **Visão geral:** árvore de pastas (com %, tamanho, alocado, itens, arquivos, pastas e
//!   data) e, ao lado, o resumo por extensão.
//! - **Maiores arquivos:** os 1000 maiores da unidade.
//! - **Limpeza:** as categorias com caixas de seleção e "Limpar selecionados".

mod grid;
mod theme;

use std::collections::{HashMap, HashSet};
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::sync::atomic::{AtomicIsize, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Once};
use std::time::Instant;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, EndPaint, GetDC, InvalidateRect,
    ReleaseDC, ScreenToClient, SelectObject, SetBkColor, SetTextColor, HBRUSH, HDC, HGDIOBJ, PAINTSTRUCT, SRCCOPY,
};
use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL, FILE_FLAGS_AND_ATTRIBUTES};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
use windows::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::UI::Controls::{
    ImageList_GetIconSize, InitCommonControlsEx, CDDS_ITEMPREPAINT, CDDS_PREPAINT, CDRF_NOTIFYITEMDRAW, CDRF_SKIPDEFAULT, DRAWITEMSTRUCT,
    HIMAGELIST, ICC_LISTVIEW_CLASSES, ICC_STANDARD_CLASSES, INITCOMMONCONTROLSEX, LVIS_SELECTED, LVM_GETITEMSTATE, LVN_COLUMNCLICK,
    LVN_ITEMCHANGED, LVN_KEYDOWN, NMHDR, NMITEMACTIVATE, NMLISTVIEW, NMLVCUSTOMDRAW, NMLVKEYDOWN, NM_CLICK, NM_CUSTOMDRAW, NM_DBLCLK,
    NM_RCLICK, ODS_DISABLED, ODS_SELECTED,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, GetFocus, GetKeyState, ReleaseCapture, SetCapture, SetFocus, VK_APPS, VK_CONTROL, VK_DELETE, VK_F10, VK_F5, VK_LEFT, VK_RETURN, VK_RIGHT, VK_SHIFT, VK_SPACE};
use windows::Win32::UI::Shell::{SHGetFileInfoW, SHFILEINFOW, SHGFI_SMALLICON, SHGFI_SYSICONINDEX, SHGFI_TYPENAME, SHGFI_USEFILEATTRIBUTES};
use windows::Win32::UI::WindowsAndMessaging::*;

use self::grid::{col, Cell, Col, HeaderStyle, Painter};
use self::theme::{Align, Brushes, Fonts};
use crate::clean::{self, Cat, Item};
use crate::scan::{self, Progress, Tree};
use crate::state::{Custom, Env};
use crate::{cache, util};

// --- Abrir / avisar ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tab {
    Overview = 0,
    Files = 1,
    Clean = 2,
}

impl Tab {
    fn from(i: usize) -> Tab {
        match i {
            1 => Tab::Files,
            2 => Tab::Clean,
            _ => Tab::Overview,
        }
    }
    fn title(self) -> &'static str {
        match self {
            Tab::Overview => "Visão geral",
            Tab::Files => "Maiores arquivos",
            Tab::Clean => "Limpeza",
        }
    }
}

const WM_FOCUS: u32 = WM_APP + 1;
const WM_LOADED: u32 = WM_APP + 2;
const WM_CLEAN: u32 = WM_APP + 3;
const WM_DELETED: u32 = WM_APP + 4;

/// HWND da janela aberta (0 = fechada, -1 = abrindo).
static WINDOW: AtomicIsize = AtomicIsize::new(0);
static PENDING_TAB: AtomicUsize = AtomicUsize::new(0);

pub fn open(env: Arc<Env>, tab: Tab) {
    match WINDOW.load(Ordering::Acquire) {
        0 => {
            if WINDOW.compare_exchange(0, -1, Ordering::AcqRel, Ordering::Acquire).is_ok() {
                PENDING_TAB.store(tab as usize, Ordering::Release);
                std::thread::spawn(move || run(env, tab));
            }
        }
        -1 => PENDING_TAB.store(tab as usize, Ordering::Release),
        h => unsafe {
            let _ = PostMessageW(Some(HWND(h as _)), WM_FOCUS, WPARAM(tab as usize), LPARAM(0));
        },
    }
}

/// A lista da limpeza mudou (análise nova, limpeza começou ou terminou).
pub fn notify_clean() {
    let h = WINDOW.load(Ordering::Acquire);
    if h > 0 {
        unsafe {
            let _ = PostMessageW(Some(HWND(h as _)), WM_CLEAN, WPARAM(0), LPARAM(0));
        }
    }
}

pub fn close() {
    let h = WINDOW.load(Ordering::Acquire);
    if h > 0 {
        unsafe {
            let _ = PostMessageW(Some(HWND(h as _)), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    }
}

// --- Medidas (DIPs) ---------------------------------------------------------------------------

const TOP: f32 = 78.0;
const TABS: f32 = 36.0;
const FOOT: f32 = 26.0;
const TOOLBAR: f32 = 48.0;
const MARGIN: f32 = 12.0;
const ROW: f32 = 24.0;
const SPLIT_GAP: f32 = 5.0;

const ID_COMBO: usize = 101;
const ID_SCAN: usize = 102;
const ID_TREE: usize = 110;
const ID_EXT: usize = 111;
const ID_FILES: usize = 112;
const ID_CLEAN: usize = 113;
const ID_ANALYZE: usize = 120;
const ID_RUN: usize = 121;
const TIMER_SCAN: usize = 1;

const TREE_COLS: &[Col] = &[
    col("Pasta", 330, false),
    col("Percentual", 96, true),
    col("Tamanho", 88, true),
    col("Alocado", 88, true),
    col("Itens", 82, true),
    col("Arquivos", 82, true),
    col("Pastas", 72, true),
    col("Modificado", 122, false),
];
const EXT_COLS: &[Col] = &[
    col("Extensão", 110, false),
    col("Tipo", 150, false),
    col("Percentual", 80, true),
    col("Tamanho", 80, true),
    col("Alocado", 80, true),
    col("Arquivos", 76, true),
];
const FILE_COLS: &[Col] = &[
    col("Arquivo", 280, false),
    col("Pasta", 460, false),
    col("Tamanho", 90, true),
    col("Alocado", 90, true),
    col("Modificado", 130, false),
];
const CLEAN_COLS: &[Col] = &[col("Item", 420, false), col("Libera", 100, true), col("Detalhes", 640, false)];

// --- Modelo -----------------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum RowKind {
    Dir(u32),
    /// "[N arquivos]" de uma pasta.
    Files(u32),
    /// Um arquivo da pasta (índice na lista lida).
    File(u32, u32),
}

#[derive(Clone, Copy)]
struct Row {
    kind: RowKind,
    depth: u16,
}

struct FileEntry {
    name: String,
    size: u64,
    alloc: u64,
    mtime: u32,
}

/// Valores de uma linha da árvore (para desenhar e ordenar).
struct Vals {
    size: u64,
    alloc: u64,
    files: u64,
    dirs: u64,
    mtime: u32,
}

enum CleanRow {
    Group(Cat),
    Item(usize),
    Info(String),
}

/// Resultado de uma verificação ou da leitura do cache.
struct Loaded {
    generation: u64,
    drive: char,
    tree: Option<Tree>,
    fresh: bool,
}

enum Deleted {
    Dir(u32),
    File { dir: u32, name: String, size: u64, alloc: u64 },
}

struct DeleteResult {
    what: Deleted,
    result: Result<(), String>,
}

struct App {
    hwnd: HWND,
    env: Arc<Env>,
    scale: f32,
    fonts: Fonts,
    brushes: Brushes,
    icons: HIMAGELIST,
    icon_px: i32,
    icon_cache: HashMap<String, i32>,
    type_cache: HashMap<String, String>,
    folder_icon: i32,
    drive_icon: i32,

    combo: HWND,
    btn_scan: HWND,
    btn_analyze: HWND,
    btn_run: HWND,
    tree_lv: HWND,
    ext_lv: HWND,
    files_lv: HWND,
    clean_lv: HWND,
    styles: [Box<HeaderStyle>; 4],
    row_lists: Vec<HIMAGELIST>,

    tab: Tab,
    tab_rects: Vec<RECT>,
    split: f32,
    dragging: bool,

    drives: Vec<char>,
    drive: char,
    disk: Option<(u64, u64)>,
    tree: Option<Tree>,
    tree_fresh: bool,
    loading: bool,
    scanning: Option<(Arc<Progress>, Instant)>,
    generation: u64,
    slot: Arc<Mutex<Option<Loaded>>>,
    status: String,

    rows: Vec<Row>,
    expanded: HashSet<u32>,
    files_open: HashSet<u32>,
    files_cache: HashMap<u32, Vec<FileEntry>>,
    tree_sort: (usize, bool),
    ext_sort: (usize, bool),
    files_sort: (usize, bool),

    items: Vec<Item>,
    clean_rows: Vec<CleanRow>,
    checked: HashMap<String, bool>,
    analyzing: bool,
    cleaning: bool,
    analyzed_at: u64,
    dry_run: bool,

    deleting: bool,
    deleted_slot: Arc<Mutex<Option<DeleteResult>>>,
}

// --- Thread da janela -------------------------------------------------------------------------

fn run(env: Arc<Env>, tab: Tab) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let icc = INITCOMMONCONTROLSEX {
            dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_LISTVIEW_CLASSES | ICC_STANDARD_CLASSES,
        };
        let _ = InitCommonControlsEx(&icc);
        theme::init_dark_app();
        static REGISTER: Once = Once::new();
        REGISTER.call_once(|| {
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(wndproc),
                lpszClassName: w!("IslandCleanupWindow"),
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                hbrBackground: HBRUSH::default(),
                hIcon: LoadIconW(None, IDI_APPLICATION).unwrap_or_default(),
                ..Default::default()
            };
            RegisterClassExW(&wc);
        });
        let Ok(hwnd) = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("IslandCleanupWindow"),
            w!("Espaço em disco · Dynamic Island"),
            WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            1200,
            760,
            None,
            None,
            None,
            None,
        ) else {
            WINDOW.store(0, Ordering::Release);
            return;
        };
        theme::dark_window(hwnd);
        let app = Box::new(App::new(hwnd, env.clone(), tab));
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(app) as isize);
        WINDOW.store(hwnd.0 as isize, Ordering::Release);
        let app = &mut *(GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut App);
        app.place_window();
        app.layout();
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        let pending = Tab::from(PENDING_TAB.load(Ordering::Acquire));
        app.set_tab(pending);
        app.start();
        env.send(Custom::Window(true));
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            if !IsDialogMessageW(hwnd, &msg).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        WINDOW.store(0, Ordering::Release);
        env.send(Custom::Window(false));
        // A árvore (dezenas de MB) já foi liberada: devolve as páginas livres ao Windows.
        if let Ok(heap) = windows::Win32::System::Memory::GetProcessHeap() {
            windows::Win32::System::Memory::HeapCompact(heap, windows::Win32::System::Memory::HEAP_FLAGS(0));
        }
        let _ = windows::Win32::System::ProcessStatus::K32EmptyWorkingSet(windows::Win32::System::Threading::GetCurrentProcess());
    }
}

unsafe fn app_of<'a>(hwnd: HWND) -> Option<&'a mut App> {
    let p = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut App;
    (!p.is_null()).then(|| &mut *p)
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_NCDESTROY {
        let p = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut App;
        if !p.is_null() {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            drop(Box::from_raw(p));
        }
        PostQuitMessage(0);
        return DefWindowProcW(hwnd, msg, wp, lp);
    }
    let Some(app) = app_of(hwnd) else { return DefWindowProcW(hwnd, msg, wp, lp) };
    match msg {
        WM_SIZE => {
            app.layout();
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            app.paint();
            LRESULT(0)
        }
        WM_GETMINMAXINFO => {
            let mm = &mut *(lp.0 as *mut MINMAXINFO);
            mm.ptMinTrackSize = POINT { x: (760.0 * app.scale) as i32, y: (460.0 * app.scale) as i32 };
            LRESULT(0)
        }
        WM_DPICHANGED => {
            let r = &*(lp.0 as *const RECT);
            app.dpi_changed((wp.0 & 0xFFFF) as u32, r);
            LRESULT(0)
        }
        WM_TIMER if wp.0 == TIMER_SCAN => {
            app.invalidate_top();
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            app.mouse_down(POINT { x: (lp.0 & 0xFFFF) as i16 as i32, y: ((lp.0 >> 16) & 0xFFFF) as i16 as i32 });
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            app.mouse_move(POINT { x: (lp.0 & 0xFFFF) as i16 as i32, y: ((lp.0 >> 16) & 0xFFFF) as i16 as i32 });
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            if app.dragging {
                app.dragging = false;
                let _ = ReleaseCapture();
            }
            LRESULT(0)
        }
        WM_SETCURSOR => {
            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            let _ = ScreenToClient(hwnd, &mut pt);
            if app.on_splitter(pt) && (lp.0 & 0xFFFF) as u32 == HTCLIENT {
                SetCursor(LoadCursorW(None, IDC_SIZEWE).ok());
                return LRESULT(1);
            }
            DefWindowProcW(hwnd, msg, wp, lp)
        }
        WM_COMMAND => {
            app.command((wp.0 & 0xFFFF) as usize, ((wp.0 >> 16) & 0xFFFF) as u32);
            LRESULT(0)
        }
        WM_NOTIFY => app.notify(&*(lp.0 as *const NMHDR), lp),
        WM_DRAWITEM => {
            app.draw_button(&*(lp.0 as *const DRAWITEMSTRUCT));
            LRESULT(1)
        }
        WM_CTLCOLORLISTBOX | WM_CTLCOLOREDIT | WM_CTLCOLORSTATIC => {
            let hdc = HDC(wp.0 as _);
            SetTextColor(hdc, theme::TEXT);
            SetBkColor(hdc, theme::HEADER);
            LRESULT(app.brushes.get(theme::HEADER).0 as isize)
        }
        WM_CONTEXTMENU => {
            let target = HWND(wp.0 as _);
            app.context_menu(target, lp);
            LRESULT(0)
        }
        WM_FOCUS => {
            if IsIconic(hwnd).as_bool() {
                let _ = ShowWindow(hwnd, SW_RESTORE);
            }
            let _ = SetForegroundWindow(hwnd);
            app.set_tab(Tab::from(wp.0));
            LRESULT(0)
        }
        WM_LOADED => {
            app.loaded();
            LRESULT(0)
        }
        WM_CLEAN => {
            app.clean_changed();
            LRESULT(0)
        }
        WM_DELETED => {
            app.deleted();
            LRESULT(0)
        }
        WM_CLOSE => {
            if let Some((p, _)) = &app.scanning {
                p.cancel.store(true, Ordering::Relaxed);
            }
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

fn style_for(cols: &[Col], fonts: &Fonts, sort: (usize, bool)) -> Box<HeaderStyle> {
    Box::new(HeaderStyle {
        cols: cols.to_vec(),
        font: std::cell::Cell::new(fonts.normal),
        icon_font: std::cell::Cell::new(fonts.icon_small),
        sort: std::cell::Cell::new(Some(sort)),
        brushes: Brushes::new(),
    })
}

fn sys_icon(path: &str, attrs: FILE_FLAGS_AND_ATTRIBUTES, use_attrs: bool) -> (usize, i32) {
    let w = util::wide(path);
    let mut sfi = SHFILEINFOW::default();
    let flags = SHGFI_SYSICONINDEX | SHGFI_SMALLICON | if use_attrs { SHGFI_USEFILEATTRIBUTES } else { Default::default() };
    let list = unsafe { SHGetFileInfoW(PCWSTR(w.as_ptr()), attrs, Some(&mut sfi), std::mem::size_of::<SHFILEINFOW>() as u32, flags) };
    (list, sfi.iIcon)
}

fn type_name(ext: &str) -> String {
    if ext.is_empty() {
        return "Arquivo".into();
    }
    let w = util::wide(&format!(".{ext}"));
    let mut sfi = SHFILEINFOW::default();
    unsafe {
        SHGetFileInfoW(
            PCWSTR(w.as_ptr()),
            FILE_ATTRIBUTE_NORMAL,
            Some(&mut sfi),
            std::mem::size_of::<SHFILEINFOW>() as u32,
            SHGFI_TYPENAME | SHGFI_USEFILEATTRIBUTES,
        );
    }
    let n = sfi.szTypeName.iter().position(|&c| c == 0).unwrap_or(0);
    String::from_utf16_lossy(&sfi.szTypeName[..n])
}

fn create_child(parent: HWND, class: PCWSTR, text: &str, style: u32, id: usize) -> HWND {
    let t = util::wide(text);
    unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class,
            PCWSTR(t.as_ptr()),
            WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | WS_TABSTOP.0 | style),
            0,
            0,
            0,
            0,
            Some(parent),
            Some(HMENU(id as _)),
            None,
            None,
        )
        .unwrap_or_default()
    }
}

fn set_text(hwnd: HWND, s: &str) {
    let w = util::wide(s);
    unsafe {
        let _ = SetWindowTextW(hwnd, PCWSTR(w.as_ptr()));
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}

fn copy_text(hwnd: HWND, s: &str) {
    let w: Vec<u16> = s.encode_utf16().chain([0]).collect();
    unsafe {
        if OpenClipboard(Some(hwnd)).is_err() {
            return;
        }
        let _ = EmptyClipboard();
        if let Ok(h) = GlobalAlloc(GMEM_MOVEABLE, w.len() * 2) {
            let p = GlobalLock(h) as *mut u16;
            if !p.is_null() {
                std::ptr::copy_nonoverlapping(w.as_ptr(), p, w.len());
                let _ = GlobalUnlock(h);
                let _ = SetClipboardData(13, Some(windows::Win32::Foundation::HANDLE(h.0)));
            }
        }
        let _ = CloseClipboard();
    }
}

fn open_in_explorer(path: &str, select: bool) {
    let mut cmd = std::process::Command::new("explorer.exe");
    if select {
        cmd.raw_arg(format!("/select,\"{path}\""));
    } else {
        cmd.raw_arg(format!("\"{path}\""));
    }
    let _ = cmd.spawn();
}

fn open_terminal(dir: &str) {
    if crate::shell::spawn("wt.exe", &["-d", dir]).is_err() {
        open_in_explorer(dir, false);
    }
}

fn confirm(hwnd: HWND, title: &str, text: &str) -> bool {
    let t = util::wide(text);
    let c = util::wide(title);
    unsafe { MessageBoxW(Some(hwnd), PCWSTR(t.as_ptr()), PCWSTR(c.as_ptr()), MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2) == IDYES }
}

fn message(hwnd: HWND, title: &str, text: &str) {
    let t = util::wide(text);
    let c = util::wide(title);
    unsafe {
        MessageBoxW(Some(hwnd), PCWSTR(t.as_ptr()), PCWSTR(c.as_ptr()), MB_OK | MB_ICONINFORMATION);
    }
}

impl App {
    fn new(hwnd: HWND, env: Arc<Env>, tab: Tab) -> App {
        let scale = unsafe { GetDpiForWindow(hwnd) } as f32 / 96.0;
        let hdc = unsafe { GetDC(Some(hwnd)) };
        let fonts = Fonts::new(scale, hdc);
        unsafe { ReleaseDC(Some(hwnd), hdc) };
        let (list, folder_icon) = sys_icon("pasta", FILE_ATTRIBUTE_DIRECTORY, true);
        let icons = HIMAGELIST(list as _);
        let (mut cx, mut cy) = (16, 16);
        unsafe {
            let _ = ImageList_GetIconSize(icons, Some(&mut cx), Some(&mut cy));
        }
        let drives = util::fixed_drives();
        let drive = if drives.contains(&'C') { 'C' } else { drives.first().copied().unwrap_or('C') };
        let tree_sort = (3, true);
        let ext_sort = (4, true);
        let files_sort = (2, true);
        let styles = [
            style_for(TREE_COLS, &fonts, tree_sort),
            style_for(EXT_COLS, &fonts, ext_sort),
            style_for(FILE_COLS, &fonts, files_sort),
            {
                let s = style_for(CLEAN_COLS, &fonts, (0, false));
                s.sort.set(None);
                s
            },
        ];
        let tree_lv = grid::create(hwnd, ID_TREE, TREE_COLS, scale, &styles[0]);
        let ext_lv = grid::create(hwnd, ID_EXT, EXT_COLS, scale, &styles[1]);
        let files_lv = grid::create(hwnd, ID_FILES, FILE_COLS, scale, &styles[2]);
        let clean_lv = grid::create(hwnd, ID_CLEAN, CLEAN_COLS, scale, &styles[3]);
        let combo = create_child(hwnd, w!("COMBOBOX"), "", (CBS_DROPDOWNLIST as u32) | WS_VSCROLL.0, ID_COMBO);
        theme::theme(combo, w!("DarkMode_CFD"));
        let btn_scan = create_child(hwnd, w!("BUTTON"), "Verificar", BS_OWNERDRAW as u32, ID_SCAN);
        let btn_analyze = create_child(hwnd, w!("BUTTON"), "Analisar de novo", BS_OWNERDRAW as u32, ID_ANALYZE);
        let btn_run = create_child(hwnd, w!("BUTTON"), "Limpar selecionados", BS_OWNERDRAW as u32, ID_RUN);
        let mut app = App {
            hwnd,
            env,
            scale,
            fonts,
            brushes: Brushes::new(),
            icons,
            icon_px: cx,
            icon_cache: HashMap::new(),
            type_cache: HashMap::new(),
            folder_icon,
            drive_icon: folder_icon,
            combo,
            btn_scan,
            btn_analyze,
            btn_run,
            tree_lv,
            ext_lv,
            files_lv,
            clean_lv,
            styles,
            row_lists: Vec::new(),
            tab,
            tab_rects: Vec::new(),
            split: 0.66,
            dragging: false,
            drives,
            drive,
            disk: None,
            tree: None,
            tree_fresh: false,
            loading: false,
            scanning: None,
            generation: 0,
            slot: Arc::new(Mutex::new(None)),
            status: String::new(),
            rows: Vec::new(),
            expanded: HashSet::new(),
            files_open: HashSet::new(),
            files_cache: HashMap::new(),
            tree_sort,
            ext_sort,
            files_sort,
            items: Vec::new(),
            clean_rows: Vec::new(),
            checked: HashMap::new(),
            analyzing: false,
            cleaning: false,
            analyzed_at: 0,
            dry_run: false,
            deleting: false,
            deleted_slot: Arc::new(Mutex::new(None)),
        };
        app.apply_fonts();
        for d in app.drives.clone() {
            let label = match util::disk_space(d) {
                Some((total, free)) => format!("{d}:   {} livres de {}", util::size(free), util::size(total)),
                None => format!("{d}:"),
            };
            let w = util::wide(&label);
            unsafe {
                SendMessageW(combo, CB_ADDSTRING, None, Some(LPARAM(w.as_ptr() as isize)));
            }
        }
        let sel = app.drives.iter().position(|&d| d == app.drive).unwrap_or(0);
        unsafe {
            SendMessageW(combo, CB_SETCURSEL, Some(WPARAM(sel)), None);
        }
        app
    }

    fn px(&self, v: f32) -> i32 {
        (v * self.scale).round() as i32
    }

    fn apply_fonts(&mut self) {
        let rowh = self.px(ROW);
        let old = std::mem::take(&mut self.row_lists);
        for (i, lv) in [self.tree_lv, self.ext_lv, self.files_lv, self.clean_lv].into_iter().enumerate() {
            unsafe {
                SendMessageW(lv, WM_SETFONT, Some(WPARAM(self.fonts.normal.0 as usize)), Some(LPARAM(1)));
            }
            self.row_lists.push(grid::set_row_height(lv, rowh, old.get(i).copied()));
            self.styles[i].font.set(self.fonts.normal);
            self.styles[i].icon_font.set(self.fonts.icon_small);
        }
        for h in [self.combo, self.btn_scan, self.btn_analyze, self.btn_run] {
            unsafe {
                SendMessageW(h, WM_SETFONT, Some(WPARAM(self.fonts.normal.0 as usize)), Some(LPARAM(1)));
            }
        }
    }

    fn place_window(&self) {
        unsafe {
            let monitor = windows::Win32::Graphics::Gdi::MonitorFromWindow(self.hwnd, windows::Win32::Graphics::Gdi::MONITOR_DEFAULTTONEAREST);
            let mut mi = windows::Win32::Graphics::Gdi::MONITORINFO { cbSize: std::mem::size_of::<windows::Win32::Graphics::Gdi::MONITORINFO>() as u32, ..Default::default() };
            let _ = windows::Win32::Graphics::Gdi::GetMonitorInfoW(monitor, &mut mi);
            let wa = mi.rcWork;
            let w = self.px(1240.0).min(wa.right - wa.left - 40);
            let h = self.px(780.0).min(wa.bottom - wa.top - 40);
            let x = wa.left + (wa.right - wa.left - w) / 2;
            let y = wa.top + (wa.bottom - wa.top - h) / 2;
            let _ = SetWindowPos(self.hwnd, None, x, y, w, h, SWP_NOZORDER | SWP_NOACTIVATE);
        }
    }

    fn client(&self) -> RECT {
        let mut r = RECT::default();
        unsafe {
            let _ = GetClientRect(self.hwnd, &mut r);
        }
        r
    }

    fn content(&self) -> RECT {
        let c = self.client();
        RECT { left: 0, top: self.px(TOP + TABS), right: c.right, bottom: c.bottom - self.px(FOOT) }
    }

    fn split_x(&self) -> i32 {
        let c = self.client();
        (c.right as f32 * self.split) as i32
    }

    fn on_splitter(&self, pt: POINT) -> bool {
        let content = self.content();
        let x = self.split_x();
        self.tab == Tab::Overview && pt.y >= content.top && pt.y < content.bottom && pt.x >= x && pt.x < x + self.px(SPLIT_GAP)
    }

    fn layout(&mut self) {
        let c = self.client();
        let content = self.content();
        let m = self.px(MARGIN);
        let show = |h: HWND, on: bool| unsafe {
            let _ = ShowWindow(h, if on { SW_SHOW } else { SW_HIDE });
        };
        unsafe {
            let _ = MoveWindow(self.combo, m, self.px(14.0), self.px(200.0), self.px(300.0), true);
            let _ = MoveWindow(self.btn_scan, m + self.px(208.0), self.px(13.0), self.px(112.0), self.px(28.0), true);
            let x = self.split_x();
            let (w, h) = (content.right - content.left, content.bottom - content.top);
            let _ = MoveWindow(self.tree_lv, 0, content.top, x, h, true);
            let gap = self.px(SPLIT_GAP);
            let _ = MoveWindow(self.ext_lv, x + gap, content.top, (w - x - gap).max(0), h, true);
            let _ = MoveWindow(self.files_lv, 0, content.top, w, h, true);
            let tb = self.px(TOOLBAR);
            let _ = MoveWindow(self.btn_analyze, m, content.top + self.px(10.0), self.px(150.0), self.px(28.0), true);
            let _ = MoveWindow(self.btn_run, m + self.px(158.0), content.top + self.px(10.0), self.px(250.0), self.px(28.0), true);
            let _ = MoveWindow(self.clean_lv, 0, content.top + tb, w, (h - tb).max(0), true);
        }
        show(self.tree_lv, self.tab == Tab::Overview);
        show(self.ext_lv, self.tab == Tab::Overview);
        show(self.files_lv, self.tab == Tab::Files);
        show(self.clean_lv, self.tab == Tab::Clean);
        show(self.btn_analyze, self.tab == Tab::Clean);
        show(self.btn_run, self.tab == Tab::Clean);
        let _ = c;
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    fn dpi_changed(&mut self, dpi: u32, suggested: &RECT) {
        self.scale = dpi as f32 / 96.0;
        let hdc = unsafe { GetDC(Some(self.hwnd)) };
        self.fonts = Fonts::new(self.scale, hdc);
        unsafe { ReleaseDC(Some(self.hwnd), hdc) };
        self.apply_fonts();
        grid::set_widths(self.tree_lv, TREE_COLS, self.scale);
        grid::set_widths(self.ext_lv, EXT_COLS, self.scale);
        grid::set_widths(self.files_lv, FILE_COLS, self.scale);
        grid::set_widths(self.clean_lv, CLEAN_COLS, self.scale);
        unsafe {
            let r = suggested;
            let _ = SetWindowPos(self.hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
        }
        self.layout();
    }

    fn set_tab(&mut self, tab: Tab) {
        self.tab = tab;
        self.layout();
        let focus = match tab {
            Tab::Overview => self.tree_lv,
            Tab::Files => self.files_lv,
            Tab::Clean => self.clean_lv,
        };
        unsafe {
            let _ = SetFocus(Some(focus));
        }
        if tab == Tab::Clean {
            self.env.send(Custom::Analyze(false));
        }
    }

    // --- Verificação ----------------------------------------------------------------------

    /// Abre o cache da unidade (se houver) ou começa a verificar.
    fn start(&mut self) {
        self.disk = util::disk_space(self.drive);
        self.clean_changed();
        let file = cache::tree_file(&self.env.data_dir, self.drive);
        if file.is_file() {
            self.load_cache();
        } else {
            self.scan();
        }
    }

    fn load_cache(&mut self) {
        self.generation += 1;
        self.loading = true;
        self.status = "Abrindo a última verificação…".into();
        let (slot, hwnd, generation, drive) = (self.slot.clone(), self.hwnd.0 as isize, self.generation, self.drive);
        let file = cache::tree_file(&self.env.data_dir, drive);
        std::thread::spawn(move || {
            let tree = cache::load(&file).ok();
            *slot.lock().unwrap() = Some(Loaded { generation, drive, tree, fresh: false });
            unsafe {
                let _ = PostMessageW(Some(HWND(hwnd as _)), WM_LOADED, WPARAM(0), LPARAM(0));
            }
        });
        self.invalidate_top();
    }

    fn scan(&mut self) {
        // A exclusão em andamento usa os índices da árvore atual.
        if self.deleting {
            return;
        }
        if let Some((p, _)) = self.scanning.take() {
            p.cancel.store(true, Ordering::Relaxed);
        }
        self.generation += 1;
        let progress = Arc::new(Progress::default());
        self.scanning = Some((progress.clone(), Instant::now()));
        set_text(self.btn_scan, "Cancelar");
        let (slot, hwnd, generation, drive) = (self.slot.clone(), self.hwnd.0 as isize, self.generation, self.drive);
        let data_dir = self.env.data_dir.clone();
        let ctx = self.env.ctx.clone();
        std::thread::spawn(move || {
            let tree = scan::scan(&format!("{drive}:\\"), scan::default_threads(), &progress);
            if let Some(t) = &tree {
                ctx.log(format!("verificação de {drive}: {} pastas, {} arquivos em {} ms", t.dirs.len(), t.dirs[0].files, t.took_ms));
                if let Err(e) = cache::save(t, &cache::tree_file(&data_dir, drive)) {
                    ctx.log(format!("não foi possível gravar o cache: {e}"));
                }
                let _ = cache::save_artifacts(&t.artifacts(), &cache::artifacts_file(&data_dir, drive));
            }
            *slot.lock().unwrap() = Some(Loaded { generation, drive, tree, fresh: true });
            unsafe {
                let _ = PostMessageW(Some(HWND(hwnd as _)), WM_LOADED, WPARAM(0), LPARAM(0));
            }
        });
        unsafe {
            SetTimer(Some(self.hwnd), TIMER_SCAN, 150, None);
        }
        self.invalidate_top();
    }

    fn cancel_scan(&mut self) {
        if let Some((p, _)) = &self.scanning {
            p.cancel.store(true, Ordering::Relaxed);
        }
    }

    fn loaded(&mut self) {
        let Some(l) = self.slot.lock().unwrap().take() else { return };
        if l.generation != self.generation {
            return;
        }
        let was_scan = l.fresh;
        self.loading = false;
        self.status.clear();
        if was_scan {
            self.scanning = None;
            unsafe {
                let _ = KillTimer(Some(self.hwnd), TIMER_SCAN);
            }
            set_text(self.btn_scan, "Verificar");
        }
        match l.tree {
            Some(t) => {
                self.tree = Some(t);
                self.tree_fresh = was_scan;
                self.reset_tree();
                if was_scan {
                    self.env.send(Custom::Scanned);
                }
            }
            None if was_scan => self.status = "Verificação cancelada.".into(),
            None => {
                // Cache inválido: verifica de novo.
                self.scan();
                return;
            }
        }
        let _ = l.drive;
        self.disk = util::disk_space(self.drive);
        self.invalidate_top();
    }

    fn reset_tree(&mut self) {
        self.expanded.clear();
        self.files_open.clear();
        self.files_cache.clear();
        self.expanded.insert(0);
        if let Some(t) = &mut self.tree {
            sort_exts(t, self.ext_sort);
            sort_top(t, self.files_sort);
        }
        self.rebuild();
        if !self.rows.is_empty() {
            grid::select(self.tree_lv, 0);
        }
        grid::set_count(self.ext_lv, self.tree.as_ref().map_or(0, |t| t.exts.len()));
        grid::set_count(self.files_lv, self.tree.as_ref().map_or(0, |t| t.top.len()));
    }

    fn change_drive(&mut self) {
        let i = unsafe { SendMessageW(self.combo, CB_GETCURSEL, None, None).0 };
        let Some(&d) = self.drives.get(i.max(0) as usize) else { return };
        if d == self.drive {
            return;
        }
        if self.deleting {
            let cur = self.drives.iter().position(|&x| x == self.drive).unwrap_or(0);
            unsafe {
                SendMessageW(self.combo, CB_SETCURSEL, Some(WPARAM(cur)), None);
            }
            return;
        }
        self.cancel_scan();
        self.scanning = None;
        unsafe {
            let _ = KillTimer(Some(self.hwnd), TIMER_SCAN);
        }
        set_text(self.btn_scan, "Verificar");
        self.drive = d;
        self.tree = None;
        self.rows.clear();
        grid::set_count(self.tree_lv, 0);
        grid::set_count(self.ext_lv, 0);
        grid::set_count(self.files_lv, 0);
        self.start();
    }

    // --- Árvore ---------------------------------------------------------------------------

    fn vals(&self, kind: RowKind) -> Vals {
        let t = self.tree.as_ref().unwrap();
        match kind {
            RowKind::Dir(i) => {
                let d = &t.dirs[i as usize];
                Vals { size: d.size, alloc: d.alloc, files: d.files as u64, dirs: d.dirs as u64, mtime: d.mtime }
            }
            RowKind::Files(i) => {
                let d = &t.dirs[i as usize];
                Vals { size: d.own_size, alloc: d.own_alloc, files: d.own_files as u64, dirs: 0, mtime: d.own_mtime }
            }
            RowKind::File(i, j) => match self.files_cache.get(&i).and_then(|v| v.get(j as usize)) {
                Some(f) => Vals { size: f.size, alloc: f.alloc, files: 1, dirs: 0, mtime: f.mtime },
                None => Vals { size: 0, alloc: 0, files: 0, dirs: 0, mtime: 0 },
            },
        }
    }

    fn row_name(&self, kind: RowKind) -> String {
        let t = self.tree.as_ref().unwrap();
        match kind {
            RowKind::Dir(i) => t.name(i).to_string(),
            RowKind::Files(i) => {
                let n = t.dirs[i as usize].own_files;
                format!("[{} {} em {}]", util::count(n as u64), if n == 1 { "arquivo" } else { "arquivos" }, t.name(i))
            }
            RowKind::File(i, j) => self.files_cache.get(&i).and_then(|v| v.get(j as usize)).map(|f| f.name.clone()).unwrap_or_default(),
        }
    }

    fn row_path(&self, kind: RowKind) -> String {
        let t = self.tree.as_ref().unwrap();
        match kind {
            RowKind::Dir(i) | RowKind::Files(i) => t.path(i),
            RowKind::File(i, _) => util::join(&t.path(i), &self.row_name(kind)),
        }
    }

    fn sort_key_cmp(&self, a: RowKind, b: RowKind) -> std::cmp::Ordering {
        let (col, desc) = self.tree_sort;
        let ord = if col == 0 {
            self.row_name(a).to_lowercase().cmp(&self.row_name(b).to_lowercase())
        } else {
            let (va, vb) = (self.vals(a), self.vals(b));
            match col {
                2 => va.size.cmp(&vb.size),
                4 => (va.files + va.dirs).cmp(&(vb.files + vb.dirs)),
                5 => va.files.cmp(&vb.files),
                6 => va.dirs.cmp(&vb.dirs),
                7 => va.mtime.cmp(&vb.mtime),
                _ => va.alloc.cmp(&vb.alloc).then(va.size.cmp(&vb.size)),
            }
        };
        if desc {
            ord.reverse()
        } else {
            ord
        }
    }

    fn rebuild(&mut self) {
        let keep = grid::selected(self.tree_lv).and_then(|i| self.rows.get(i)).map(|r| r.kind);
        let mut rows = Vec::new();
        if self.tree.as_ref().is_some_and(|t| !t.dirs.is_empty()) {
            self.push_dir(&mut rows, 0, 0);
        }
        self.rows = rows;
        grid::set_count(self.tree_lv, self.rows.len());
        if let Some(k) = keep {
            if let Some(i) = self.rows.iter().position(|r| r.kind == k) {
                grid::select(self.tree_lv, i);
            }
        }
    }

    fn push_dir(&self, rows: &mut Vec<Row>, i: u32, depth: u16) {
        rows.push(Row { kind: RowKind::Dir(i), depth });
        if !self.expanded.contains(&i) {
            return;
        }
        let t = self.tree.as_ref().unwrap();
        let mut kids: Vec<RowKind> = t.children(i).map(RowKind::Dir).collect();
        if t.dirs[i as usize].own_files > 0 {
            kids.push(RowKind::Files(i));
        }
        kids.sort_by(|a, b| self.sort_key_cmp(*a, *b));
        for k in kids {
            match k {
                RowKind::Dir(c) => self.push_dir(rows, c, depth + 1),
                RowKind::Files(d) => {
                    rows.push(Row { kind: k, depth: depth + 1 });
                    if self.files_open.contains(&d) {
                        let mut files: Vec<RowKind> =
                            (0..self.files_cache.get(&d).map_or(0, |v| v.len()) as u32).map(|j| RowKind::File(d, j)).collect();
                        files.sort_by(|a, b| self.sort_key_cmp(*a, *b));
                        rows.extend(files.into_iter().map(|f| Row { kind: f, depth: depth + 2 }));
                    }
                }
                RowKind::File(..) => {}
            }
        }
    }

    fn expandable(&self, kind: RowKind) -> bool {
        let t = self.tree.as_ref().unwrap();
        match kind {
            RowKind::Dir(i) => t.children(i).next().is_some() || t.dirs[i as usize].own_files > 0,
            RowKind::Files(_) => true,
            RowKind::File(..) => false,
        }
    }

    fn is_open(&self, kind: RowKind) -> bool {
        match kind {
            RowKind::Dir(i) => self.expanded.contains(&i),
            RowKind::Files(i) => self.files_open.contains(&i),
            RowKind::File(..) => false,
        }
    }

    fn set_open(&mut self, kind: RowKind, open: bool) {
        match kind {
            RowKind::Dir(i) => {
                if open {
                    self.expanded.insert(i);
                } else {
                    self.expanded.remove(&i);
                }
            }
            RowKind::Files(i) => {
                if open {
                    if !self.files_cache.contains_key(&i) {
                        let path = self.tree.as_ref().unwrap().path(i);
                        let files = scan::files_of(&path)
                            .into_iter()
                            .map(|e| FileEntry { name: e.name(), size: e.size, alloc: e.alloc, mtime: e.mtime })
                            .collect();
                        self.files_cache.insert(i, files);
                    }
                    self.files_open.insert(i);
                } else {
                    self.files_open.remove(&i);
                }
            }
            RowKind::File(..) => return,
        }
        self.rebuild();
    }

    fn toggle_row(&mut self, i: usize) {
        let Some(row) = self.rows.get(i).copied() else { return };
        if self.expandable(row.kind) {
            let open = !self.is_open(row.kind);
            self.set_open(row.kind, open);
            if let Some(j) = self.rows.iter().position(|r| r.kind == row.kind) {
                grid::select(self.tree_lv, j);
            }
        }
    }

    fn tree_cells(&self, i: usize) -> Vec<Cell> {
        let Some(row) = self.rows.get(i).copied() else { return Vec::new() };
        let t = self.tree.as_ref().unwrap();
        let v = self.vals(row.kind);
        let parent_alloc = match row.kind {
            RowKind::Dir(d) => {
                let p = t.dirs[d as usize].parent;
                if p == scan::NONE {
                    v.alloc
                } else {
                    t.dirs[p as usize].alloc
                }
            }
            RowKind::Files(d) | RowKind::File(d, _) => t.dirs[d as usize].alloc,
        };
        let frac = if parent_alloc == 0 { 0.0 } else { v.alloc as f32 / parent_alloc as f32 };
        let (icon, dim) = match row.kind {
            RowKind::Dir(0) => (Some(self.drive_icon), false),
            RowKind::Dir(d) => (Some(self.folder_icon), t.dirs[d as usize].is(scan::F_DENIED)),
            RowKind::Files(_) => (None, true),
            RowKind::File(..) => (None, false),
        };
        let icon = match row.kind {
            RowKind::File(..) => Some(self.cached_icon(&self.row_name(row.kind))),
            _ => icon,
        };
        let chevron = self.expandable(row.kind).then(|| self.is_open(row.kind));
        let mut name = self.row_name(row.kind);
        if matches!(row.kind, RowKind::Dir(d) if t.dirs[d as usize].is(scan::F_DENIED)) {
            name.push_str("  (sem acesso)");
        }
        let is_file = matches!(row.kind, RowKind::File(..));
        vec![
            Cell::Name { depth: row.depth, chevron, icon, text: name, bold: row.depth == 0, dim },
            Cell::Bar { frac, text: util::percent(v.alloc, parent_alloc) },
            Cell::Num(util::size(v.size)),
            Cell::Num(util::size(v.alloc)),
            Cell::Num(if is_file { String::new() } else { util::count(v.files + v.dirs) }),
            Cell::Num(if is_file { String::new() } else { util::count(v.files) }),
            Cell::Num(if is_file { String::new() } else { util::count(v.dirs) }),
            Cell::Text(util::date(v.mtime as u64)),
        ]
    }

    /// Ícone pela extensão (sem tocar no arquivo).
    fn cached_icon(&self, name: &str) -> i32 {
        let ext = Path::new(name).extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
        if let Some(i) = self.icon_cache.get(&ext) {
            return *i;
        }
        let i = sys_icon(&format!("x.{ext}"), FILE_ATTRIBUTE_NORMAL, true).1;
        // SAFETY: o cache é só um memo; a janela tem uma única thread.
        let cache = &self.icon_cache as *const _ as *mut HashMap<String, i32>;
        unsafe {
            (*cache).insert(ext, i);
        }
        i
    }

    fn cached_type(&self, ext: &str) -> String {
        if let Some(t) = self.type_cache.get(ext) {
            return t.clone();
        }
        let t = type_name(ext);
        let cache = &self.type_cache as *const _ as *mut HashMap<String, String>;
        unsafe {
            (*cache).insert(ext.to_string(), t.clone());
        }
        t
    }

    fn ext_cells(&self, i: usize) -> Vec<Cell> {
        let Some(t) = &self.tree else { return Vec::new() };
        let Some(e) = t.exts.get(i) else { return Vec::new() };
        let total = t.dirs.first().map_or(0, |d| d.alloc);
        // A cor segue a posição por tamanho alocado (estável ao reordenar).
        let rank = t.exts.iter().filter(|x| x.alloc > e.alloc).count();
        let label = if e.ext.is_empty() { "(sem extensão)".to_string() } else { format!(".{}", e.ext) };
        vec![
            Cell::Swatch { color: theme::ext_color(rank), icon: Some(self.cached_icon(&format!("x.{}", e.ext))), text: label },
            Cell::Dim(self.cached_type(&e.ext)),
            Cell::Bar { frac: if total == 0 { 0.0 } else { e.alloc as f32 / total as f32 }, text: util::percent(e.alloc, total) },
            Cell::Num(util::size(e.size)),
            Cell::Num(util::size(e.alloc)),
            Cell::Num(util::count(e.count as u64)),
        ]
    }

    fn file_cells(&self, i: usize) -> Vec<Cell> {
        let Some(t) = &self.tree else { return Vec::new() };
        let Some(f) = t.top.get(i) else { return Vec::new() };
        vec![
            Cell::Name { depth: 0, chevron: None, icon: Some(self.cached_icon(&f.name)), text: f.name.clone(), bold: false, dim: false },
            Cell::Dim(t.path(f.dir)),
            Cell::Num(util::size(f.size)),
            Cell::Num(util::size(f.alloc)),
            Cell::Text(util::date(f.mtime as u64)),
        ]
    }

    // --- Limpeza --------------------------------------------------------------------------

    fn is_on(&self, item: &Item) -> bool {
        self.checked.get(&item.id).copied().unwrap_or(item.default_on)
    }

    fn clean_changed(&mut self) {
        {
            let s = self.env.shared.lock().unwrap();
            self.items = s.items.clone();
            self.analyzing = s.analyzing;
            self.cleaning = s.cleaning;
            self.analyzed_at = s.analyzed_at;
            self.dry_run = s.dry_run;
        }
        let mut rows = Vec::new();
        if self.items.is_empty() {
            rows.push(CleanRow::Info(if self.analyzing || self.analyzed_at == 0 {
                "Analisando o que dá para limpar…".into()
            } else {
                "Nada para limpar agora.".into()
            }));
        }
        for cat in Cat::ALL {
            let idx: Vec<usize> = self.items.iter().enumerate().filter(|(_, it)| it.cat == cat).map(|(i, _)| i).collect();
            if idx.is_empty() {
                continue;
            }
            rows.push(CleanRow::Group(cat));
            rows.extend(idx.into_iter().map(CleanRow::Item));
        }
        self.clean_rows = rows;
        grid::set_count(self.clean_lv, self.clean_rows.len());
        self.update_run_button();
        unsafe {
            let _ = EnableWindow(self.btn_analyze, !(self.analyzing || self.cleaning));
        }
        set_text(self.btn_analyze, if self.analyzing { "Analisando…" } else { "Analisar de novo" });
        self.invalidate_toolbar();
    }

    fn selected_items(&self) -> Vec<&Item> {
        self.items.iter().filter(|i| self.is_on(i)).collect()
    }

    fn update_run_button(&self) {
        let sel = self.selected_items();
        let total = clean::total(&sel.iter().map(|i| (*i).clone()).collect::<Vec<_>>());
        let label = if self.cleaning {
            "Limpando…".to_string()
        } else if sel.is_empty() {
            "Nada selecionado".to_string()
        } else {
            let verb = if self.dry_run { "Simular limpeza" } else { "Limpar selecionados" };
            if total > 0 {
                format!("{verb} · {}", util::size(total))
            } else {
                verb.to_string()
            }
        };
        set_text(self.btn_run, &label);
        unsafe {
            let _ = EnableWindow(self.btn_run, !self.cleaning && !sel.is_empty());
        }
    }

    fn clean_cells(&self, i: usize) -> Vec<Cell> {
        match self.clean_rows.get(i) {
            Some(CleanRow::Group(cat)) => {
                let all: Vec<&Item> = self.items.iter().filter(|it| it.cat == *cat).collect();
                let sel: u64 = all.iter().filter(|it| self.is_on(it)).filter_map(|it| it.size).sum();
                let total: u64 = all.iter().filter_map(|it| it.size).sum();
                vec![
                    Cell::Group { glyph: cat.glyph(), text: format!("{}  ·  {} selecionados de {}", cat.title(), util::size(sel), util::size(total)) },
                    Cell::Empty,
                    Cell::Empty,
                ]
            }
            Some(CleanRow::Item(k)) => {
                let it = &self.items[*k];
                vec![
                    Cell::Check { on: self.is_on(it), text: it.title.clone(), warn: it.warning.is_some() },
                    Cell::Num(it.size.map(util::size).unwrap_or_else(|| "?".into())),
                    Cell::Dim(it.detail.clone()),
                ]
            }
            Some(CleanRow::Info(t)) => vec![Cell::Dim(t.clone()), Cell::Empty, Cell::Empty],
            None => Vec::new(),
        }
    }

    fn toggle_clean(&mut self, i: usize) {
        match self.clean_rows.get(i) {
            Some(CleanRow::Item(k)) => {
                let it = &self.items[*k];
                let on = !self.is_on(it);
                self.checked.insert(it.id.clone(), on);
            }
            Some(CleanRow::Group(cat)) => {
                let all: Vec<(String, bool)> = self.items.iter().filter(|it| it.cat == *cat).map(|it| (it.id.clone(), self.is_on(it))).collect();
                let on = !all.iter().all(|(_, on)| *on);
                for (id, _) in all {
                    self.checked.insert(id, on);
                }
            }
            _ => return,
        }
        unsafe {
            let _ = InvalidateRect(Some(self.clean_lv), None, false);
        }
        self.update_run_button();
    }

    fn run_clean(&mut self) {
        let sel: Vec<Item> = self.selected_items().into_iter().cloned().collect();
        if sel.is_empty() || self.cleaning {
            return;
        }
        let total = clean::total(&sel);
        let mut text = format!(
            "{} {} itens{}?\n\n",
            if self.dry_run { "Simular a limpeza de" } else { "Limpar" },
            sel.len(),
            if total > 0 { format!(" (≈ {})", util::size(total)) } else { String::new() }
        );
        for it in sel.iter().take(14) {
            text.push_str(&format!("•  {}  {}\n", it.title, it.size.map(util::size).unwrap_or_default()));
        }
        if sel.len() > 14 {
            text.push_str(&format!("…e mais {}\n", sel.len() - 14));
        }
        let warnings: Vec<&String> = sel.iter().filter_map(|i| i.warning.as_ref()).collect();
        if !warnings.is_empty() {
            text.push_str("\nAtenção:\n");
            for w in warnings {
                text.push_str(&format!("⚠  {w}\n"));
            }
        }
        if self.dry_run {
            text.push_str("\n(\"Só simular\" está ligado: nada será apagado.)");
        } else {
            text.push_str("\nTemporários, caches e node_modules são apagados de vez (não vão para a Lixeira).");
        }
        if !confirm(self.hwnd, "Limpeza", &text) {
            return;
        }
        self.env.send(Custom::Clean(sel.into_iter().map(|i| i.id).collect()));
    }

    // --- Seleção, menus e exclusão --------------------------------------------------------

    /// (caminho, é pasta, o que é na árvore) do item selecionado na aba atual.
    fn selection(&self) -> Option<(String, bool, Option<Deleted>)> {
        let t = self.tree.as_ref()?;
        match self.tab {
            Tab::Overview => {
                let row = self.rows.get(grid::selected(self.tree_lv)?)?;
                let path = self.row_path(row.kind);
                Some(match row.kind {
                    RowKind::Dir(i) => (path, true, (i != 0).then_some(Deleted::Dir(i))),
                    RowKind::Files(_) => (path, true, None),
                    RowKind::File(d, j) => {
                        let f = self.files_cache.get(&d)?.get(j as usize)?;
                        (path, false, Some(Deleted::File { dir: d, name: f.name.clone(), size: f.size, alloc: f.alloc }))
                    }
                })
            }
            Tab::Files => {
                let f = t.top.get(grid::selected(self.files_lv)?)?;
                let path = util::join(&t.path(f.dir), &f.name);
                Some((path, false, Some(Deleted::File { dir: f.dir, name: f.name.clone(), size: f.size, alloc: f.alloc })))
            }
            Tab::Clean => None,
        }
    }

    fn context_menu(&mut self, target: HWND, lp: LPARAM) {
        let (mut x, mut y) = ((lp.0 & 0xFFFF) as i16 as i32, ((lp.0 >> 16) & 0xFFFF) as i16 as i32);
        let lv = match self.tab {
            Tab::Overview => self.tree_lv,
            Tab::Files => self.files_lv,
            Tab::Clean => self.clean_lv,
        };
        if target != lv {
            return;
        }
        if x == -1 && y == -1 {
            // Pelo teclado: abre na linha selecionada.
            let Some(i) = grid::selected(lv) else { return };
            let r = grid::row_rect(lv, i);
            let mut pt = POINT { x: r.left + self.px(40.0), y: r.bottom };
            unsafe {
                let _ = windows::Win32::Graphics::Gdi::ClientToScreen(lv, &mut pt);
            }
            (x, y) = (pt.x, pt.y);
        }
        if self.tab == Tab::Clean {
            let Some(CleanRow::Item(k)) = grid::selected(lv).and_then(|i| self.clean_rows.get(i)) else { return };
            let Some(open) = self.items[*k].open.clone() else { return };
            if self.popup(&[(1, "Abrir no Explorer", true)], x, y) == 1 {
                open_in_explorer(&open.to_string_lossy(), false);
            }
            return;
        }
        let Some((path, is_dir, what)) = self.selection() else { return };
        let can_delete = what.is_some() && !self.deleting && self.scanning.is_none();
        let choice = self.popup(
            &[
                (1, "Abrir no Explorer", true),
                (2, "Abrir no Terminal", true),
                (3, "Copiar caminho\tCtrl+C", true),
                (0, "", true),
                (4, "Mover para a Lixeira\tDel", can_delete),
                (5, "Excluir permanentemente…\tShift+Del", can_delete),
            ],
            x,
            y,
        );
        let dir = if is_dir { path.clone() } else { Path::new(&path).parent().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default() };
        match choice {
            1 => open_in_explorer(&path, true),
            2 => open_terminal(&dir),
            3 => copy_text(self.hwnd, &path),
            4 => self.delete_selected(false),
            5 => self.delete_selected(true),
            _ => {}
        }
    }

    fn popup(&self, items: &[(usize, &str, bool)], x: i32, y: i32) -> usize {
        unsafe {
            let Ok(menu) = CreatePopupMenu() else { return 0 };
            for (id, text, enabled) in items {
                if *id == 0 {
                    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
                } else {
                    let w = util::wide(text);
                    let flags = if *enabled { MF_STRING } else { MF_STRING | MF_GRAYED };
                    let _ = AppendMenuW(menu, flags, *id, PCWSTR(w.as_ptr()));
                }
            }
            let r = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON, x, y, None, self.hwnd, None);
            let _ = DestroyMenu(menu);
            r.0 as usize
        }
    }

    fn delete_selected(&mut self, permanent: bool) {
        if self.deleting || self.scanning.is_some() {
            return;
        }
        let Some((path, is_dir, Some(what))) = self.selection() else { return };
        let (size, extra) = match &what {
            Deleted::Dir(i) => {
                let d = &self.tree.as_ref().unwrap().dirs[*i as usize];
                (d.size, format!(" · {} arquivos em {} pastas", util::count(d.files as u64), util::count(d.dirs as u64)))
            }
            Deleted::File { size, .. } => (*size, String::new()),
        };
        let kind = if is_dir { "a pasta" } else { "o arquivo" };
        let text = if permanent {
            format!("Excluir permanentemente {kind}?\n\n{path}\n{}{extra}\n\nNão vai para a Lixeira e não dá para desfazer.", util::size(size))
        } else {
            format!("Mover {kind} para a Lixeira?\n\n{path}\n{}{extra}", util::size(size))
        };
        if !confirm(self.hwnd, if permanent { "Excluir permanentemente" } else { "Mover para a Lixeira" }, &text) {
            return;
        }
        self.deleting = true;
        self.status = format!("{} {path}…", if permanent { "Excluindo" } else { "Movendo para a Lixeira" });
        self.invalidate_top();
        let (slot, hwnd, ctx) = (self.deleted_slot.clone(), self.hwnd.0 as isize, self.env.ctx.clone());
        std::thread::spawn(move || {
            unsafe {
                let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            }
            let result = if permanent {
                clean::delete::delete(Path::new(&path), false).and_then(|o| {
                    ctx.log(format!("excluído pela janela: {path} ({})", util::size(o.freed)));
                    if o.failed > 0 {
                        Err(format!("{} itens ficaram (em uso ou sem permissão)", o.failed))
                    } else {
                        Ok(())
                    }
                })
            } else {
                let r = clean::delete::recycle(&[path.clone()], Some(HWND(hwnd as _)));
                if r.is_ok() {
                    ctx.log(format!("para a Lixeira pela janela: {path}"));
                }
                r
            };
            // Algo pode ter ficado: só desconta da árvore o que sumiu de verdade.
            let result = match result {
                Err(e) if !clean::exists(Path::new(&path)) => {
                    ctx.log(format!("aviso: {e}"));
                    Ok(())
                }
                r => r,
            };
            *slot.lock().unwrap() = Some(DeleteResult { what, result });
            unsafe {
                let _ = PostMessageW(Some(HWND(hwnd as _)), WM_DELETED, WPARAM(0), LPARAM(0));
            }
        });
    }

    fn deleted(&mut self) {
        self.deleting = false;
        let Some(r) = self.deleted_slot.lock().unwrap().take() else { return };
        match r.result {
            Ok(()) => {
                if let Some(t) = &mut self.tree {
                    match &r.what {
                        Deleted::Dir(i) => t.remove_dir(*i),
                        Deleted::File { dir, name, size, alloc } => {
                            t.remove_file(*dir, *size, *alloc);
                            t.top.retain(|f| !(f.dir == *dir && f.name == *name));
                            if let Some(v) = self.files_cache.get_mut(dir) {
                                v.retain(|f| f.name != *name);
                            }
                        }
                    }
                    if let Some(t) = &self.tree {
                        let _ = cache::save(t, &cache::tree_file(&self.env.data_dir, self.drive));
                        let _ = cache::save_artifacts(&t.artifacts(), &cache::artifacts_file(&self.env.data_dir, self.drive));
                    }
                }
                self.rebuild();
                grid::set_count(self.files_lv, self.tree.as_ref().map_or(0, |t| t.top.len()));
                self.status.clear();
            }
            Err(e) => {
                self.status.clear();
                message(self.hwnd, "Não foi possível excluir", &e);
            }
        }
        self.disk = util::disk_space(self.drive);
        self.invalidate_top();
    }

    // --- Eventos --------------------------------------------------------------------------

    fn command(&mut self, id: usize, code: u32) {
        match (id, code) {
            (ID_COMBO, c) if c == CBN_SELCHANGE => self.change_drive(),
            (ID_SCAN, _) => {
                if self.scanning.is_some() {
                    self.cancel_scan();
                } else {
                    self.scan();
                }
            }
            // Enter numa lista (o gerenciador de diálogo o transforma em IDOK).
            (1, _) => {
                let focus = unsafe { GetFocus() };
                if focus == self.tree_lv {
                    if let Some(i) = grid::selected(self.tree_lv) {
                        self.toggle_row(i);
                    }
                } else if focus == self.clean_lv {
                    if let Some(i) = grid::selected(self.clean_lv) {
                        self.toggle_clean(i);
                    }
                } else if focus == self.files_lv {
                    if let Some((path, _, _)) = self.selection() {
                        open_in_explorer(&path, true);
                    }
                }
            }
            (ID_ANALYZE, _) => self.env.send(Custom::Analyze(true)),
            (ID_RUN, _) => self.run_clean(),
            _ => {}
        }
    }

    fn notify(&mut self, hdr: &NMHDR, lp: LPARAM) -> LRESULT {
        let id = hdr.idFrom;
        let lv = hdr.hwndFrom;
        let ctrl = unsafe { GetKeyState(VK_CONTROL.0 as i32) } < 0;
        let shift = unsafe { GetKeyState(VK_SHIFT.0 as i32) } < 0;
        match hdr.code {
            NM_CUSTOMDRAW if [ID_TREE, ID_EXT, ID_FILES, ID_CLEAN].contains(&id) => {
                let cd = unsafe { &*(lp.0 as *const NMLVCUSTOMDRAW) };
                if cd.nmcd.dwDrawStage == CDDS_PREPAINT {
                    return LRESULT(CDRF_NOTIFYITEMDRAW as isize);
                }
                if cd.nmcd.dwDrawStage == CDDS_ITEMPREPAINT {
                    let i = cd.nmcd.dwItemSpec;
                    let cells = match id {
                        ID_TREE => self.tree_cells(i),
                        ID_EXT => self.ext_cells(i),
                        ID_FILES => self.file_cells(i),
                        _ => self.clean_cells(i),
                    };
                    let state = unsafe { SendMessageW(lv, LVM_GETITEMSTATE, Some(WPARAM(i)), Some(LPARAM(LVIS_SELECTED.0 as isize))).0 };
                    let selected = state as u32 & LVIS_SELECTED.0 != 0;
                    let focused = unsafe { GetFocus() } == lv;
                    let p = Painter { hdc: cd.nmcd.hdc, fonts: &self.fonts, brushes: &self.brushes, icons: self.icons, icon_px: self.icon_px, scale: self.scale };
                    p.row(lv, i, selected, focused, &cells);
                    return LRESULT(CDRF_SKIPDEFAULT as isize);
                }
                LRESULT(0)
            }
            LVN_ITEMCHANGED => {
                let nm = unsafe { &*(lp.0 as *const NMLISTVIEW) };
                if nm.uChanged.0 & 8 != 0 {
                    self.invalidate_footer();
                }
                LRESULT(0)
            }
            LVN_COLUMNCLICK => {
                let nm = unsafe { &*(lp.0 as *const NMLISTVIEW) };
                self.sort_by(id, nm.iSubItem as usize);
                LRESULT(0)
            }
            NM_DBLCLK => {
                let nm = unsafe { &*(lp.0 as *const NMITEMACTIVATE) };
                if nm.iItem >= 0 {
                    match id {
                        ID_TREE => self.toggle_row(nm.iItem as usize),
                        ID_CLEAN => self.toggle_clean(nm.iItem as usize),
                        ID_FILES => {
                            if let Some((path, _, _)) = self.selection() {
                                open_in_explorer(&path, true);
                            }
                        }
                        _ => {}
                    }
                }
                LRESULT(0)
            }
            NM_CLICK => {
                let nm = unsafe { &*(lp.0 as *const NMITEMACTIVATE) };
                if let Some((row, c)) = grid::hit(lv, nm.ptAction) {
                    let r = grid::cell_rect(lv, row, 0);
                    let x = nm.ptAction.x - r.left;
                    match id {
                        ID_TREE if c == 0 => {
                            if let Some(rw) = self.rows.get(row) {
                                let (x0, x1) = grid::name_layout(rw.depth, self.scale);
                                if x >= x0 - self.px(4.0) && x < x1 + self.px(2.0) {
                                    self.toggle_row(row);
                                }
                            }
                        }
                        ID_CLEAN if c == 0 && x < self.px(48.0) => self.toggle_clean(row),
                        _ => {}
                    }
                }
                LRESULT(0)
            }
            NM_RCLICK => LRESULT(0),
            LVN_KEYDOWN => {
                let kd = unsafe { &*(lp.0 as *const NMLVKEYDOWN) };
                let vk = kd.wVKey;
                let sel = grid::selected(lv);
                if vk == VK_F5.0 {
                    self.scan();
                } else if vk == VK_DELETE.0 && id != ID_CLEAN && id != ID_EXT {
                    self.delete_selected(shift);
                } else if ctrl && vk == b'C' as u16 {
                    if let Some((path, _, _)) = self.selection() {
                        copy_text(self.hwnd, &path);
                    }
                } else if (vk == VK_APPS.0 || (shift && vk == VK_F10.0)) && sel.is_some() {
                    self.context_menu(lv, LPARAM(-1));
                } else if id == ID_TREE {
                    if let Some(i) = sel {
                        self.tree_key(i, vk);
                    }
                } else if id == ID_CLEAN && vk == VK_SPACE.0 {
                    if let Some(i) = sel {
                        self.toggle_clean(i);
                    }
                }
                LRESULT(0)
            }
            _ => LRESULT(0),
        }
    }

    fn tree_key(&mut self, i: usize, vk: u16) {
        let Some(row) = self.rows.get(i).copied() else { return };
        if vk == VK_RIGHT.0 {
            if self.expandable(row.kind) && !self.is_open(row.kind) {
                self.toggle_row(i);
            } else if self.is_open(row.kind) && i + 1 < self.rows.len() {
                grid::select(self.tree_lv, i + 1);
            }
        } else if vk == VK_LEFT.0 {
            if self.is_open(row.kind) {
                self.toggle_row(i);
            } else if let Some(p) = (0..i).rev().find(|&j| self.rows[j].depth < row.depth) {
                grid::select(self.tree_lv, p);
            }
        } else if vk == VK_RETURN.0 {
            self.toggle_row(i);
        }
    }

    fn sort_by(&mut self, id: usize, c: usize) {
        let flip = |s: (usize, bool), c: usize, default_desc: bool| if s.0 == c { (c, !s.1) } else { (c, default_desc) };
        match id {
            ID_TREE => {
                self.tree_sort = flip(self.tree_sort, c, c != 0);
                if self.tree_sort.0 == 1 {
                    self.tree_sort.0 = 3; // Percentual = alocado
                }
                self.styles[0].sort.set(Some(if c == 1 { (1, self.tree_sort.1) } else { self.tree_sort }));
                self.rebuild();
            }
            ID_EXT => {
                self.ext_sort = flip(self.ext_sort, c, c >= 2);
                self.styles[1].sort.set(Some(self.ext_sort));
                if let Some(t) = &mut self.tree {
                    sort_exts(t, self.ext_sort);
                }
            }
            ID_FILES => {
                self.files_sort = flip(self.files_sort, c, c >= 2);
                self.styles[2].sort.set(Some(self.files_sort));
                if let Some(t) = &mut self.tree {
                    sort_top(t, self.files_sort);
                }
            }
            _ => return,
        }
        let lv = match id {
            ID_TREE => self.tree_lv,
            ID_EXT => self.ext_lv,
            _ => self.files_lv,
        };
        unsafe {
            let _ = InvalidateRect(Some(lv), None, false);
            let header = HWND(SendMessageW(lv, windows::Win32::UI::Controls::LVM_GETHEADER, None, None).0 as _);
            let _ = InvalidateRect(Some(header), None, false);
        }
    }

    fn mouse_down(&mut self, pt: POINT) {
        if self.on_splitter(pt) {
            self.dragging = true;
            unsafe {
                SetCapture(self.hwnd);
            }
            return;
        }
        if let Some(i) = self.tab_rects.iter().position(|r| pt.x >= r.left && pt.x < r.right && pt.y >= r.top && pt.y < r.bottom) {
            self.set_tab(Tab::from(i));
        }
    }

    fn mouse_move(&mut self, pt: POINT) {
        if self.dragging {
            let c = self.client();
            if c.right > 0 {
                self.split = (pt.x as f32 / c.right as f32).clamp(0.3, 0.85);
                self.layout();
            }
        }
    }

    fn draw_button(&self, d: &DRAWITEMSTRUCT) {
        let primary = d.CtlID as usize == ID_RUN || (d.CtlID as usize == ID_SCAN && self.scanning.is_none());
        let disabled = d.itemState.0 & ODS_DISABLED.0 != 0;
        let pressed = d.itemState.0 & ODS_SELECTED.0 != 0;
        let r = d.rcItem;
        theme::fill(d.hDC, &r, theme::BG, &self.brushes);
        let color = match (disabled, primary, pressed) {
            (true, _, _) => theme::BUTTON,
            (_, true, false) => theme::ACCENT,
            (_, true, true) => theme::FILL,
            (_, false, true) => theme::BUTTON_HOT,
            _ => theme::BUTTON,
        };
        theme::round_fill(d.hDC, &r, self.px(6.0), color);
        let mut buf = [0u16; 128];
        let n = unsafe { GetWindowTextW(d.hwndItem, &mut buf) } as usize;
        let text = String::from_utf16_lossy(&buf[..n]);
        let fg = if disabled { theme::FAINT } else { theme::TEXT };
        theme::text(d.hDC, &text, &theme::inset(&r, self.px(8.0), 0), self.fonts.normal, fg, Align::Center);
    }

    // --- Pintura --------------------------------------------------------------------------

    fn invalidate_top(&self) {
        let c = self.client();
        let r = RECT { left: 0, top: 0, right: c.right, bottom: self.px(TOP) };
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), Some(&r), false);
        }
        self.invalidate_footer();
    }

    fn invalidate_footer(&self) {
        let c = self.client();
        let r = RECT { left: 0, top: c.bottom - self.px(FOOT), right: c.right, bottom: c.bottom };
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), Some(&r), false);
        }
    }

    fn invalidate_toolbar(&self) {
        let content = self.content();
        let r = RECT { top: content.top, bottom: content.top + self.px(TOOLBAR), ..content };
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), Some(&r), false);
        }
    }

    fn paint(&mut self) {
        unsafe {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(self.hwnd, &mut ps);
            let c = self.client();
            let mem = CreateCompatibleDC(Some(hdc));
            let bmp = CreateCompatibleBitmap(hdc, c.right.max(1), c.bottom.max(1));
            let old = SelectObject(mem, HGDIOBJ(bmp.0));
            self.paint_into(mem, &c);
            let _ = BitBlt(hdc, 0, 0, c.right, c.bottom, Some(mem), 0, 0, SRCCOPY);
            SelectObject(mem, old);
            let _ = DeleteObject(HGDIOBJ(bmp.0));
            let _ = DeleteDC(mem);
            let _ = EndPaint(self.hwnd, &ps);
        }
    }

    fn paint_into(&mut self, hdc: HDC, c: &RECT) {
        let b = &self.brushes;
        theme::fill(hdc, c, theme::BG, b);
        let m = self.px(MARGIN);
        let top = RECT { left: 0, top: 0, right: c.right, bottom: self.px(TOP) };
        theme::fill(hdc, &top, theme::BAR_BG, b);

        // Andamento / estado da verificação.
        let left_w = (c.right as f32 * 0.52) as i32;
        let status_r = RECT { left: m + self.px(332.0), top: self.px(12.0), right: left_w, bottom: self.px(42.0) };
        let bar_r = RECT { left: m, top: self.px(52.0), right: left_w, bottom: self.px(58.0) };
        let (status, frac) = self.scan_status();
        theme::text(hdc, &status, &status_r, self.fonts.small, theme::DIM, Align::Left);
        theme::fill(hdc, &bar_r, theme::TRACK, b);
        if frac > 0.0 {
            let w = ((bar_r.right - bar_r.left) as f32 * frac.min(1.0)) as i32;
            theme::fill(hdc, &RECT { right: bar_r.left + w, ..bar_r }, theme::ACCENT, b);
        }
        let sub = RECT { left: m, top: self.px(58.0), right: left_w, bottom: self.px(76.0) };
        let detail = self.scan_detail();
        theme::text(hdc, &detail, &sub, self.fonts.small, theme::FAINT, Align::Left);

        // Espaço da unidade.
        let rx = left_w + self.px(24.0);
        if let Some((total, free)) = self.disk {
            let used = total.saturating_sub(free);
            let title = RECT { left: rx, top: self.px(10.0), right: c.right - m, bottom: self.px(32.0) };
            theme::text(hdc, &format!("Disco {}:", self.drive), &title, self.fonts.big, theme::TEXT, Align::Left);
            let line = format!(
                "Total {}   ·   Usado {} ({})   ·   Livre {} ({})",
                util::size(total),
                util::size(used),
                util::percent(used, total),
                util::size(free),
                util::percent(free, total)
            );
            let lr = RECT { left: rx, top: self.px(34.0), right: c.right - m, bottom: self.px(50.0) };
            theme::text(hdc, &line, &lr, self.fonts.small, theme::DIM, Align::Left);
            let ub = RECT { left: rx, top: self.px(54.0), right: c.right - m, bottom: self.px(60.0) };
            theme::fill(hdc, &ub, theme::TRACK, b);
            let f = if total == 0 { 0.0 } else { used as f32 / total as f32 };
            let color = if f > 0.95 {
                theme::DANGER
            } else if f > 0.85 {
                theme::WARN
            } else {
                theme::GREEN
            };
            theme::fill(hdc, &RECT { right: ub.left + ((ub.right - ub.left) as f32 * f) as i32, ..ub }, color, b);
        }

        // Abas.
        let ty = self.px(TOP);
        let tabs = RECT { left: 0, top: ty, right: c.right, bottom: ty + self.px(TABS) };
        theme::fill(hdc, &tabs, theme::BG, b);
        theme::fill(hdc, &RECT { top: tabs.bottom - 1, ..tabs }, theme::LINE, b);
        self.tab_rects.clear();
        let mut x = m;
        for t in [Tab::Overview, Tab::Files, Tab::Clean] {
            let mut label = t.title().to_string();
            if t == Tab::Clean {
                let total = clean::total(&self.items.iter().filter(|i| self.is_on(i)).cloned().collect::<Vec<_>>());
                if total > 0 {
                    label = format!("{label}  ·  {}", util::size(total));
                }
            }
            let w = theme::text_width(hdc, &label, self.fonts.bold) + self.px(24.0);
            let r = RECT { left: x, top: ty, right: x + w, bottom: tabs.bottom };
            let active = self.tab == t;
            theme::text(hdc, &label, &r, if active { self.fonts.bold } else { self.fonts.normal }, if active { theme::TEXT } else { theme::DIM }, Align::Center);
            if active {
                theme::fill(hdc, &RECT { left: r.left + self.px(8.0), right: r.right - self.px(8.0), top: r.bottom - self.px(3.0), bottom: r.bottom - 1 }, theme::ACCENT, b);
            }
            self.tab_rects.push(r);
            x += w + self.px(4.0);
        }

        // Barra da limpeza.
        if self.tab == Tab::Clean {
            let content = self.content();
            let tb = RECT { top: content.top, bottom: content.top + self.px(TOOLBAR), ..content };
            theme::fill(hdc, &tb, theme::BG, b);
            let note_r = RECT { left: m + self.px(420.0), top: tb.top, right: tb.right - m, bottom: tb.bottom };
            let mut note = String::new();
            if self.analyzed_at > 0 {
                note.push_str(&format!("Analisado {}. ", util::ago(self.analyzed_at)));
            }
            if self.items.iter().any(|i| i.cat == Cat::Docker) {
                note.push_str("O prune do Docker e o que é apagado no WSL liberam espaço dentro dos discos virtuais; \"Compactar\" devolve ao Windows.");
            } else if self.dry_run {
                note.push_str("\"Só simular\" está ligado nas configurações do plugin.");
            }
            theme::text(hdc, &note, &note_r, self.fonts.small, theme::DIM, Align::Left);
        }

        // Splitter.
        if self.tab == Tab::Overview {
            let content = self.content();
            let x = self.split_x();
            theme::fill(hdc, &RECT { left: x, right: x + self.px(SPLIT_GAP), ..content }, theme::BG, b);
        }

        // Rodapé.
        let foot = RECT { left: 0, top: c.bottom - self.px(FOOT), right: c.right, bottom: c.bottom };
        theme::fill(hdc, &foot, theme::BAR_BG, b);
        let text = self.footer_text();
        theme::text(hdc, &text, &RECT { left: m, right: c.right - m, ..foot }, self.fonts.small, theme::DIM, Align::Left);
    }

    fn scan_status(&self) -> (String, f32) {
        if let Some((p, started)) = &self.scanning {
            let files = p.files.load(Ordering::Relaxed);
            let alloc = p.alloc.load(Ordering::Relaxed);
            let used = self.disk.map(|(t, f)| t.saturating_sub(f)).unwrap_or(0);
            let frac = if used == 0 { 0.0 } else { alloc as f32 / used as f32 };
            return (
                format!("Verificando…  {} arquivos · {} · {} s", util::count(files), util::size(alloc), started.elapsed().as_secs()),
                frac.min(0.99),
            );
        }
        if self.loading {
            return ("Abrindo a última verificação…".into(), 0.0);
        }
        if !self.status.is_empty() {
            return (self.status.clone(), 0.0);
        }
        match &self.tree {
            Some(t) if self.tree_fresh => (format!("Verificação completa em {} s", format!("{:.1}", t.took_ms as f64 / 1000.0).replace('.', ",")), 1.0),
            Some(t) => (format!("Verificação de {} ({})", util::date(t.scanned_at), util::ago(t.scanned_at)), 1.0),
            None => ("Sem verificação".into(), 0.0),
        }
    }

    fn scan_detail(&self) -> String {
        if let Some((p, _)) = &self.scanning {
            return p.current.lock().map(|c| c.clone()).unwrap_or_default();
        }
        match &self.tree {
            Some(t) => {
                let mut s = format!("{} arquivos · {} pastas", util::count(t.dirs[0].files as u64), util::count(t.dirs[0].dirs as u64));
                if t.denied > 0 {
                    s.push_str(&format!(" · {} pastas sem acesso (só com administrador)", util::count(t.denied as u64)));
                }
                if !self.tree_fresh {
                    s.push_str(" · F5 verifica de novo");
                }
                s
            }
            None => String::new(),
        }
    }

    fn footer_text(&self) -> String {
        match self.tab {
            Tab::Clean => {
                let sel = self.selected_items();
                format!(
                    "{} de {} itens selecionados · Espaço marca/desmarca · clique no grupo marca todos",
                    sel.len(),
                    self.items.len()
                )
            }
            Tab::Overview if self.tree.is_some() => match grid::selected(self.tree_lv).and_then(|i| self.rows.get(i)) {
                Some(r) => {
                    let v = self.vals(r.kind);
                    format!("{}   ·   {} ({} alocado)   ·   hardlinks contam em cada nome (o total pode passar do usado)", self.row_path(r.kind), util::size(v.size), util::size(v.alloc))
                }
                None => String::new(),
            },
            Tab::Files => self.selection().map(|(p, _, _)| p).unwrap_or_default(),
            Tab::Overview => String::new(),
        }
    }
}

impl Drop for App {
    fn drop(&mut self) {
        for il in self.row_lists.drain(..) {
            unsafe {
                let _ = windows::Win32::UI::Controls::ImageList_Destroy(Some(il));
            }
        }
    }
}

fn sort_exts(t: &mut Tree, (col, desc): (usize, bool)) {
    t.exts.sort_by(|a, b| {
        let o = match col {
            0 => a.ext.cmp(&b.ext),
            3 => a.size.cmp(&b.size),
            5 => a.count.cmp(&b.count),
            _ => a.alloc.cmp(&b.alloc),
        };
        if desc {
            o.reverse()
        } else {
            o
        }
    });
}

fn sort_top(t: &mut Tree, (col, desc): (usize, bool)) {
    let paths: HashMap<u32, String> = if col == 1 { t.top.iter().map(|f| (f.dir, t.path(f.dir).to_lowercase())).collect() } else { HashMap::new() };
    t.top.sort_by(|a, b| {
        let o = match col {
            0 => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
            1 => paths[&a.dir].cmp(&paths[&b.dir]),
            3 => a.alloc.cmp(&b.alloc),
            4 => a.mtime.cmp(&b.mtime),
            _ => a.size.cmp(&b.size),
        };
        if desc {
            o.reverse()
        } else {
            o
        }
    });
}
