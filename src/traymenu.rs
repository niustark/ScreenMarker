// 托盘右键菜单 —— 自己画的圆角浮层（不用系统菜单）。
//
// 为什么要自己造窗口：系统弹出菜单的边框永远是方的，圆角/抗锯齿都改不了。
// 这里用分层窗口（和工具条同一套路）：3 倍超采样画好再缩回 1 倍，
// 边缘按圆角覆盖率补 alpha、预乘 RGB，最后 UpdateLayeredWindow 提交。
//
// 性能：每一行的「冷/热」两版在打开时各渲染一次并缓存，鼠标划过只做
// 内存拷回 + 提交，不再每次重画 GDI —— 之前悬停要整块重绘，消息循环被
// 占住，系统会把指针换成「忙/加载中」，看着像在加载什么东西。
//
// 行为对齐系统菜单：点外面 / 失焦 / Esc 都会关掉；
// 「开机启动」那一行画成开关，点一下就地翻转，菜单不消失。

use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::autostart;

// 尺寸都按「逻辑像素」写，绘制/布局时统一乘缩放
const ROW_W: i32 = 138;
const ROW_H: i32 = 28;
const SEP_H: i32 = 9;
const RADIUS: i32 = 9;
/// 左右内边距
const PAD_X: i32 = 19;
/// 超采样倍数：整幅按 3 倍画再缩回 1 倍，文字/胶囊/滑块都是平滑边
const SS: i32 = 3;
/// 整体尺寸系数（版面按逻辑像素设计，这里统一缩放）
const UI_SCALE: f32 = 1.0;

/// (id, 行高)：id=0 是分隔线
const ITEMS: [(usize, i32); 4] = [
    (crate::ID_AUTOSTART, ROW_H),
    (crate::ID_ABOUT, ROW_H),
    (crate::ID_SEP, SEP_H),
    (crate::ID_EXIT, ROW_H),
];

static mut MENU_HWND: usize = 0;
static mut HOT: i32 = -1;
static mut S: f32 = 1.0;

/// 分层位图（提交给窗口的那块）
static mut L_DIB: usize = 0;
static mut L_DC: usize = 0;
static mut L_BITS: *mut u32 = core::ptr::null_mut();
static mut L_W: i32 = 0;
static mut L_H: i32 = 0;

/// 合成后的整幅像素（ARGB 预乘）
static mut FRAME: Vec<u32> = Vec::new();
/// 每行预渲染好的冷/热两版
static mut STRIPS: Vec<Strip> = Vec::new();

struct Strip {
    gy: i32,
    hh: i32,
    cold: Vec<u32>,
    hot: Vec<u32>,
}

fn rgb(r: u32, g: u32, b: u32) -> COLORREF {
    COLORREF(r | (g << 8) | (b << 16))
}

const C_BG: (u32, u32, u32) = (255, 255, 255);
const C_BG_HOT: (u32, u32, u32) = (242, 242, 242);
const C_TEXT: (u32, u32, u32) = (31, 31, 31);
const C_SUB: (u32, u32, u32) = (110, 110, 116);
const C_SEP: (u32, u32, u32) = (218, 220, 224);
const C_SW_ON: (u32, u32, u32) = (31, 31, 31);
const C_SW_OFF: (u32, u32, u32) = (209, 209, 214);
const C_KNOB: (u32, u32, u32) = (255, 255, 255);
const C_EDGE: (u32, u32, u32) = (226, 226, 230);

fn solid(c: (u32, u32, u32)) -> HBRUSH {
    unsafe { CreateSolidBrush(rgb(c.0, c.1, c.2)) }
}

fn font(height_px: i32, weight: i32) -> HFONT {
    unsafe {
        CreateFontW(
            -height_px.max(9),
            0,
            0,
            0,
            weight,
            0,
            0,
            0,
            DEFAULT_CHARSET.0 as u32,
            0,
            0,
            ANTIALIASED_QUALITY.0 as u32,
            0,
            w!("Microsoft YaHei UI"),
        )
    }
}

pub fn is_open() -> bool {
    unsafe { MENU_HWND != 0 }
}

/// 第 index 行的顶部（逻辑像素）
fn item_top(index: usize) -> f32 {
    let mut top = 0.0f32;
    for (i, (_, h)) in ITEMS.iter().enumerate() {
        if i == index {
            return top;
        }
        top += *h as f32;
    }
    top
}

fn items_height() -> i32 {
    ITEMS.iter().map(|(_, h)| *h).sum()
}

fn hit_index(y: i32) -> i32 {
    let s = unsafe { S };
    let mut top = 0.0f32;
    for (i, (id, h)) in ITEMS.iter().enumerate() {
        let hh = *h as f32 * s;
        if (y as f32) >= top && (y as f32) < top + hh {
            // 分隔线不接受悬停/点击
            return if *id == 0 { -1 } else { i as i32 };
        }
        top += hh;
    }
    -1
}

/// 打开菜单（pt 是屏幕坐标，一般就是光标位置）
pub fn open(pt: POINT) {
    unsafe {
        // 先把窗口挪到光标处，再问它「你这块屏多少 DPI」。
        // 不用 GetDpiForMonitor：PerMonitorV2 进程调它经常直接回 96，
        // 菜单就会按 1.0 缩放画出来（忽大忽小）。GetDpiForWindow 才准。
        if MENU_HWND == 0 {
            let hinst: HINSTANCE = GetModuleHandleW(None).map(|m| m.into()).unwrap_or_default();
            let wc = WNDCLASSW {
                lpfnWndProc: Some(menu_wndproc),
                hInstance: hinst,
                lpszClassName: w!("ScreenMarkerMenu"),
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                ..Default::default()
            };
            RegisterClassW(&wc);
            let hwnd = match CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_LAYERED,
                w!("ScreenMarkerMenu"),
                w!(""),
                WS_POPUP,
                pt.x,
                pt.y,
                ROW_W,
                items_height(),
                None,
                None,
                hinst,
                None,
            ) {
                Ok(h) => h,
                Err(_) => return,
            };
            MENU_HWND = hwnd.0 as usize;
        }
        let hwnd = HWND(MENU_HWND as *mut _);
        SetWindowPos(hwnd, HWND_TOPMOST, pt.x, pt.y, ROW_W, items_height(), SWP_NOACTIVATE);

        let dpi = GetDpiForWindow(hwnd);
        let dpi = if dpi > 0 {
            dpi as f32
        } else {
            crate::canvas::screen_dpi() as f32
        };
        S = (dpi / 96.0 * UI_SCALE).clamp(0.6, 2.5);

        let w = (ROW_W as f32 * S).round() as i32;
        let h = (items_height() as f32 * S).round() as i32;

        // 贴在光标处展开；碰到屏幕/任务栏边就翻到另一侧
        let mon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let (left, top, right, bottom) = if !mon.is_invalid() && GetMonitorInfoW(mon, &mut mi).as_bool() {
            (
                mi.rcWork.left,
                mi.rcWork.top,
                mi.rcWork.right,
                mi.rcWork.bottom,
            )
        } else {
            (
                0,
                0,
                GetSystemMetrics(SM_CXSCREEN),
                GetSystemMetrics(SM_CYSCREEN),
            )
        };
        let x = pt.x.min(right - w).max(left);
        let y = if pt.y + h <= bottom {
            pt.y
        } else {
            (pt.y - h).max(top)
        };
        SetWindowPos(hwnd, HWND_TOPMOST, x, y, w, h, SWP_NOACTIVATE);

        HOT = -1;
        build_cache(w, h);
        compose();
        present(hwnd);
        let _ = ShowWindow(hwnd, SW_SHOWNORMAL);
        SetForegroundWindow(hwnd);
        SetFocus(hwnd);
    }
}

pub fn close() {
    unsafe {
        if MENU_HWND == 0 {
            return;
        }
        let hwnd = HWND(MENU_HWND as *mut _);
        MENU_HWND = 0;
        let _ = ShowWindow(hwnd, SW_HIDE);
        let _ = DestroyWindow(hwnd);
    }
}

unsafe extern "system" fn menu_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let _ = BeginPaint(hwnd, &mut ps);
            present(hwnd);
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_SETCURSOR => {
            // 自己管光标：不处理的话系统可能沿用「忙」指针，
            // 鼠标划过菜单时会像在加载什么
            SetCursor(LoadCursorW(None, IDC_ARROW).unwrap_or_default());
            LRESULT(1)
        }
        WM_MOUSEMOVE => {
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            let idx = hit_index(y);
            if idx != HOT {
                HOT = idx;
                // 只拷两行 + 提交，不重画
                compose();
                present(hwnd);
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            let idx = hit_index(y);
            if idx < 0 {
                return LRESULT(0);
            }
            let id = ITEMS[idx as usize].0;
            if id == crate::ID_AUTOSTART {
                let want = !autostart::is_enabled();
                if autostart::set_enabled(want) {
                    crate::dbg::logf!("开机启动 -> {}", if want { "开" } else { "关" });
                } else {
                    crate::dbg::log("开机启动切换失败（注册表被拒）");
                }
                // 开关就地翻转：这一行要重渲染，菜单留着让用户看到状态
                rebuild_row(idx as usize);
                compose();
                present(hwnd);
            } else if id == crate::ID_ABOUT {
                close();
                if let Ok(m) = GetModuleHandleW(None) {
                    crate::about::show(m.into());
                }
            } else if id == crate::ID_EXIT {
                close();
                PostQuitMessage(0);
            }
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            close();
            LRESULT(0)
        }
        WM_KEYDOWN => {
            if wparam.0 as u32 == 0x1B {
                close();
            }
            LRESULT(0)
        }
        WM_ACTIVATE => {
            // 点到别处 / 切走程序 → 收起
            if (wparam.0 & 0xFFFF) as u32 == WA_INACTIVE {
                close();
            }
            LRESULT(0)
        }
        WM_KILLFOCUS => {
            close();
            LRESULT(0)
        }
        WM_MOUSEACTIVATE => LRESULT(MA_ACTIVATE as isize),
        WM_NCHITTEST => LRESULT(HTCLIENT as isize),
        WM_ERASEBKGND => LRESULT(1),
        WM_DESTROY => {
            MENU_HWND = 0;
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

/// 打开时一次性渲染：每行冷/热两版
unsafe fn build_cache(w: i32, h: i32) {
    ensure_layer(w, h);
    FRAME = vec![0u32; (w * h) as usize];
    STRIPS = Vec::with_capacity(ITEMS.len());
    for i in 0..ITEMS.len() {
        STRIPS.push(build_strip(i, w));
    }
}

unsafe fn rebuild_row(index: usize) {
    let w = L_W;
    if let Some(s) = STRIPS.get_mut(index) {
        *s = build_strip(index, w);
    }
}

unsafe fn build_strip(index: usize, w: i32) -> Strip {
    let s = S;
    let gy = (item_top(index) * s).round() as i32;
    let hh = (ITEMS[index].1 as f32 * s).round().max(1.0) as i32;
    let id = ITEMS[index].0;
    let cold = render_strip(index, w, gy, hh, false);
    // 分隔线没有悬停态，直接复用冷版，省一次渲染
    let hot = if id == 0 {
        cold.clone()
    } else {
        render_strip(index, w, gy, hh, true)
    };
    Strip { gy, hh, cold, hot }
}

/// 渲染一行：3 倍超采样 → 缩回 1 倍 → 圆角 alpha（按全局 y 算，边角才连得上）
unsafe fn render_strip(index: usize, w: i32, gy: i32, hh: i32, hot: bool) -> Vec<u32> {
    let u = S * SS as f32;
    let bw = w * SS;
    let bh = hh * SS;

    let mut out = vec![0u32; (w * hh) as usize];
    let screen = GetDC(None);
    let Some((dib, dc, bits)) = new_dib(screen, bw, bh) else {
        ReleaseDC(None, screen);
        return out;
    };

    let full = RECT {
        left: 0,
        top: 0,
        right: bw,
        bottom: bh,
    };
    let bg = solid(if hot { C_BG_HOT } else { C_BG });
    FillRect(dc, &full, bg);
    let _ = DeleteObject(HGDIOBJ(bg.0));
    let _ = SetBkMode(dc, TRANSPARENT);

    let id = ITEMS[index].0;
    if id == 0 {
        // 分割线：整宽一条（和豆包一致）。按物理像素对齐，
        // 否则落在两个物理像素之间会被降采样摊薄、颜色发灰。
        let y = (((bh as f32) / 2.0 / SS as f32).round() as i32) * SS;
        let r = RECT {
            left: 0,
            top: y,
            right: bw,
            bottom: y + SS,
        };
        let b = solid(C_SEP);
        FillRect(dc, &r, b);
        let _ = DeleteObject(HGDIOBJ(b.0));
    } else if id == crate::ID_AUTOSTART {
        draw_text(dc, "开机启动", 0, bh, u, bw);
        draw_switch(dc, bw, 0, bh, u, autostart::is_enabled());
    } else if id == crate::ID_ABOUT {
        draw_text(dc, "关于", 0, bh, u, bw);
    } else if id == crate::ID_EXIT {
        draw_text(dc, "退出", 0, bh, u, bw);
    }

    // 圆角描边：按整块面板的坐标画，再靠裁剪只留下本行
    let pen = CreatePen(PS_SOLID, SS, rgb(C_EDGE.0, C_EDGE.1, C_EDGE.2));
    let old_pen = SelectObject(dc, HGDIOBJ(pen.0));
    let old_brush = SelectObject(dc, GetStockObject(NULL_BRUSH));
    let rad = (RADIUS as f32 * u) as i32;
    let panel_w = L_W;
    let panel_h = L_H;
    let _ = RoundRect(
        dc,
        0,
        -gy * SS,
        panel_w * SS,
        (panel_h - gy) * SS,
        rad,
        rad,
    );
    SelectObject(dc, old_pen);
    SelectObject(dc, old_brush);
    let _ = DeleteObject(HGDIOBJ(pen.0));

    let _ = GdiFlush();
    downsample(bits, bw, out.as_mut_ptr(), w, hh, SS);
    apply_round_alpha(out.as_mut_ptr(), w, hh, (RADIUS as f32 * S).max(1.0), gy);

    let _ = DeleteObject(HGDIOBJ(dib.0));
    let _ = DeleteDC(dc);
    ReleaseDC(None, screen);
    out
}

/// 合成整幅：每行拷冷版或热版
unsafe fn compose() {
    let (w, h) = (L_W, L_H);
    if FRAME.len() != (w * h) as usize {
        return;
    }
    for (i, s) in STRIPS.iter().enumerate() {
        let hot = HOT == i as i32;
        let src = if hot { &s.hot } else { &s.cold };
        for y in 0..s.hh {
            let gy = s.gy + y;
            if gy < 0 || gy >= h {
                continue;
            }
            let d0 = (gy * w) as usize;
            let s0 = (y * w) as usize;
            FRAME[d0..d0 + w as usize].copy_from_slice(&src[s0..s0 + w as usize]);
        }
    }
}

unsafe fn ensure_layer(w: i32, h: i32) {
    if L_DIB != 0 && L_W == w && L_H == h {
        return;
    }
    let screen = GetDC(None);
    if L_DIB != 0 {
        let _ = DeleteDC(HDC(L_DC as *mut core::ffi::c_void));
        let _ = DeleteObject(HGDIOBJ(L_DIB as *mut core::ffi::c_void));
        L_DIB = 0;
        L_DC = 0;
        L_BITS = core::ptr::null_mut();
    }
    if let Some((dib, dc, bits)) = new_dib(screen, w, h.max(1)) {
        L_DIB = dib.0 as usize;
        L_DC = dc.0 as usize;
        L_BITS = bits;
        L_W = w;
        L_H = h;
    }
    ReleaseDC(None, screen);
}

/// 把合成好的像素提交给窗口
unsafe fn present(hwnd: HWND) {
    if L_DC == 0 || L_BITS.is_null() || FRAME.is_empty() {
        return;
    }
    core::ptr::copy_nonoverlapping(FRAME.as_ptr(), L_BITS, FRAME.len());

    let screen = GetDC(None);
    let mut wr = RECT::default();
    if GetWindowRect(hwnd, &mut wr).is_err() {
        ReleaseDC(None, screen);
        return;
    }
    let pt_dst = POINT {
        x: wr.left,
        y: wr.top,
    };
    let size = SIZE {
        cx: L_W,
        cy: L_H,
    };
    let pt_src = POINT { x: 0, y: 0 };
    let bf = BLENDFUNCTION {
        BlendOp: AC_SRC_OVER as u8,
        BlendFlags: 0,
        SourceConstantAlpha: 255,
        AlphaFormat: AC_SRC_ALPHA as u8,
    };
    let _ = UpdateLayeredWindow(
        hwnd,
        screen,
        Some(&pt_dst),
        Some(&size),
        HDC(L_DC as *mut core::ffi::c_void),
        Some(&pt_src),
        COLORREF(0),
        Some(&bf),
        ULW_ALPHA,
    );
    ReleaseDC(None, screen);
}

unsafe fn new_dib(screen: HDC, w: i32, h: i32) -> Option<(HBITMAP, HDC, *mut u32)> {
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h, // 负数 = 自上而下
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits: *mut core::ffi::c_void = core::ptr::null_mut();
    let dib = CreateDIBSection(screen, &bmi, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
    if bits.is_null() {
        let _ = DeleteObject(HGDIOBJ(dib.0));
        return None;
    }
    let mem = CreateCompatibleDC(screen);
    SelectObject(mem, HGDIOBJ(dib.0));
    Some((dib, mem, bits as *mut u32))
}

/// 盒式缩小：把 ss×ss 块的 RGB 取平均，得到平滑边（alpha 之后单独算）
unsafe fn downsample(src: *const u32, sw: i32, dst: *mut u32, w: i32, h: i32, ss: i32) {
    if src.is_null() || dst.is_null() {
        return;
    }
    let s = std::slice::from_raw_parts(src, (sw * h * ss) as usize);
    let d = std::slice::from_raw_parts_mut(dst, (w * h) as usize);
    let n = (ss * ss) as u32;
    for y in 0..h {
        for x in 0..w {
            let (mut r, mut g, mut b) = (0u32, 0u32, 0u32);
            for sy in 0..ss {
                let row = (y * ss + sy) * sw;
                for sx in 0..ss {
                    let v = s[(row + x * ss + sx) as usize];
                    r += (v >> 16) & 0xFF;
                    g += (v >> 8) & 0xFF;
                    b += v & 0xFF;
                }
            }
            d[(y * w + x) as usize] = ((r / n) << 16) | ((g / n) << 8) | (b / n);
        }
    }
}

/// 圆角覆盖率 → alpha，并按 alpha 预乘 RGB（每像素 4×4 采样，边缘 17 档）
/// gy 是本段在整块面板里的 y 偏移，用来把四角算对
unsafe fn apply_round_alpha(bits: *mut u32, w: i32, h: i32, r: f32, gy: i32) {
    if bits.is_null() || w <= 0 || h <= 0 {
        return;
    }
    let (pw, ph) = (L_W as f32, L_H as f32);
    let px = std::slice::from_raw_parts_mut(bits, (w * h) as usize);
    const SUB: i32 = 4;
    let units = (SUB * SUB) as u32;
    for y in 0..h {
        let fy_base = (gy + y) as f32;
        for x in 0..w {
            let inside = x as f32 >= r
                && (x as f32) <= pw - 1.0 - r
                && fy_base >= r
                && fy_base <= ph - 1.0 - r;
            let cov = if inside {
                255u32
            } else {
                let mut hit = 0u32;
                for sy in 0..SUB {
                    for sx in 0..SUB {
                        let fx = x as f32 + (sx as f32 + 0.5) / SUB as f32;
                        let fy = fy_base + (sy as f32 + 0.5) / SUB as f32;
                        let cx = fx.clamp(r, (pw - r).max(r));
                        let cy = fy.clamp(r, (ph - r).max(r));
                        let dx = fx - cx;
                        let dy = fy - cy;
                        if dx * dx + dy * dy <= r * r {
                            hit += 1;
                        }
                    }
                }
                hit * 255 / units
            };
            let i = (y * w + x) as usize;
            let v = px[i];
            if cov >= 255 {
                px[i] = 0xFF00_0000 | (v & 0x00FF_FFFF);
            } else if cov == 0 {
                px[i] = 0;
            } else {
                let b = ((v & 0xFF) * cov / 255) & 0xFF;
                let g = (((v >> 8) & 0xFF) * cov / 255) & 0xFF;
                let rr = (((v >> 16) & 0xFF) * cov / 255) & 0xFF;
                px[i] = (cov << 24) | (rr << 16) | (g << 8) | b;
            }
        }
    }
}

/// 一行文字：统一左对齐到内边距（和「开机启动」一条竖线）
unsafe fn draw_text(mem: HDC, text: &str, y0: i32, row_h: i32, u: f32, w: i32) {
    let f = font((12.5 * u).round() as i32, 400);
    let old = SelectObject(mem, HGDIOBJ(f.0));
    SetTextColor(mem, rgb(C_TEXT.0, C_TEXT.1, C_TEXT.2));
    let mut wide: Vec<u16> = text.encode_utf16().collect();
    let mut r = RECT {
        left: (PAD_X as f32 * u) as i32,
        top: y0,
        right: w,
        bottom: y0 + row_h,
    };
    DrawTextW(
        mem,
        &mut wide,
        &mut r,
        DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | DT_LEFT,
    );
    SelectObject(mem, old);
    let _ = DeleteObject(HGDIOBJ(f.0));
}

/// 右侧开关：胶囊 + 滑块 + 开/关（开关和状态字贴得紧）
unsafe fn draw_switch(mem: HDC, w: i32, row_y: i32, row_h: i32, u: f32, on: bool) {
    // 状态文字先量宽，再定胶囊右边界，缩放下也不会把字挤出去
    let f = font((10.0 * u).round() as i32, 400);
    let old_f = SelectObject(mem, HGDIOBJ(f.0));
    let mut wide: Vec<u16> = if on {
        "开".encode_utf16().collect()
    } else {
        "关".encode_utf16().collect()
    };
    let mut tw = SIZE::default();
    let _ = GetTextExtentPoint32W(mem, &wide, &mut tw);
    let text_w = tw.cx.max((10.0 * u) as i32) as f32;

    let right = w as f32 - 13.0 * u;
    let text_left = right - text_w;
    let sw_w = 30.0 * u;
    let sw_h = 16.0 * u;
    let sw_r = text_left - 5.0 * u;
    let sw_l = sw_r - sw_w;
    let cy = row_y as f32 + row_h as f32 / 2.0;
    let sw_t = cy - sw_h / 2.0;
    let sw_b = cy + sw_h / 2.0;

    let capsule = if on { C_SW_ON } else { C_SW_OFF };
    let pen = CreatePen(PS_SOLID, 0, rgb(capsule.0, capsule.1, capsule.2));
    let brush = solid(capsule);
    let old_pen = SelectObject(mem, HGDIOBJ(pen.0));
    let old_brush = SelectObject(mem, HGDIOBJ(brush.0));
    RoundRect(
        mem,
        sw_l as i32,
        sw_t as i32,
        sw_r as i32,
        sw_b as i32,
        sw_h as i32,
        sw_h as i32,
    );

    let knob_r = 6.0 * u;
    let knob_cx = if on {
        sw_r - 2.0 * u - knob_r
    } else {
        sw_l + 2.0 * u + knob_r
    };
    let kp = CreatePen(PS_SOLID, 0, rgb(C_KNOB.0, C_KNOB.1, C_KNOB.2));
    let kb = solid(C_KNOB);
    SelectObject(mem, HGDIOBJ(kp.0));
    SelectObject(mem, HGDIOBJ(kb.0));
    let _ = Ellipse(
        mem,
        (knob_cx - knob_r) as i32,
        (cy - knob_r) as i32,
        (knob_cx + knob_r) as i32,
        (cy + knob_r) as i32,
    );
    let _ = DeleteObject(HGDIOBJ(kp.0));
    let _ = DeleteObject(HGDIOBJ(kb.0));

    SelectObject(mem, old_pen);
    SelectObject(mem, old_brush);
    let _ = DeleteObject(HGDIOBJ(pen.0));
    let _ = DeleteObject(HGDIOBJ(brush.0));

    SetTextColor(mem, rgb(C_SUB.0, C_SUB.1, C_SUB.2));
    let mut r = RECT {
        left: text_left as i32 - 2,
        top: row_y,
        right: right as i32 + 2,
        bottom: row_y + row_h,
    };
    DrawTextW(
        mem,
        &mut wide,
        &mut r,
        DT_SINGLELINE | DT_VCENTER | DT_RIGHT | DT_NOPREFIX,
    );
    SelectObject(mem, old_f);
    let _ = DeleteObject(HGDIOBJ(f.0));
}
