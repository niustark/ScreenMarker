// toolbar::tip —— 从 toolbar.rs 拆出的 tip 部分。
use super::*;

/// 首次启动「亮相」是否正在进行：此时窗口是展开尺寸，但状态仍是收纳态。
pub(crate) static mut PEEK: bool = false;
/// 亮相结束的定时器 id（只在这一处用，随意取个不冲突的小整数）
pub(crate) const HINT_TIMER_ID: usize = 0x51;
pub(crate) const HINT_HOLD_MS: u32 = 2200;
/// 亮相期间被点了一下：这一下的「抬起」要吃掉。
/// 因为展开是把主图标钉在原地，光标正好落在铅笔上，
/// 不吞掉的话抬起会被当成「点主图标」→ 刚展开又被收回，等于白点。
pub(crate) static mut PEEK_SWALLOW_UP: bool = false;

// ---------- 工具按钮悬停说明 ----------
// 与之前删掉的「收纳态气泡」不是一回事：这里是展开后逐个按钮讲功能，
// 延时 380ms 才出现，扫过按钮不会乱弹；移开/点击/收纳立刻消失。
pub(crate) static mut TIP_HWND: usize = 0;
pub(crate) static mut TIP_TEXT: String = String::new();
pub(crate) const TIP_TIMER_ID: usize = 0x53;
pub(crate) const TIP_DELAY_MS: u32 = 380;

/// 显示（或更新）提示。位置跟着光标走，右侧 / 下方空间不够就翻到另一侧。
pub(crate) unsafe fn show_tool_tip(text: &str, cursor: POINT) {
    if TIP_TEXT != text {
        TIP_TEXT.clear();
        TIP_TEXT.push_str(text);
    }
    let fs = (12.0 * SCALE).max(11.0);
    // 中文按一字一宽、ASCII 按半宽估算，够算出气泡尺寸；DrawTextW 会再做精确折行
    let units: f32 = TIP_TEXT.chars().map(|ch| if ch.is_ascii() { 0.58 } else { 1.0 }).sum();
    let text_w = units * fs;
    let w = (text_w + 26.0 * SCALE)
        .clamp(140.0 * SCALE, 360.0 * SCALE) as i32;
    let two_lines = text_w > 300.0 * SCALE;
    let h = ((if two_lines { 46.0 } else { 30.0 }) * SCALE) as i32;

    // 提示气泡只在自己的那块屏内翻边，别跑到副屏去
    let (mx, my, mw, mh) = crate::canvas::screen_bounds();
    let sx = mx + mw;
    let sy = my + mh;
    let mut x = cursor.x + (18.0 * SCALE) as i32;
    let mut y = cursor.y + (22.0 * SCALE) as i32;
    if x + w > sx {
        x = cursor.x - w - (12.0 * SCALE) as i32;
    }
    if y + h > sy {
        y = cursor.y - h - (12.0 * SCALE) as i32;
    }
    x = x.max(mx);
    y = y.max(my);

    if TIP_HWND != 0 {
        let hwnd = HWND(TIP_HWND as *mut _);
        SetWindowPos(hwnd, HWND_TOPMOST, x, y, w, h, SWP_NOACTIVATE);
        apply_round_region(hwnd, w, h);
        InvalidateRect(hwnd, None, true);
        return;
    }

    let hinst: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
    let class_name = w!("ScreenMarkerToolTip");
    let wc = WNDCLASSW {
        lpfnWndProc: Some(tip_wndproc),
        hInstance: hinst,
        hbrBackground: HBRUSH(ptr::null_mut()),
        lpszClassName: class_name,
        ..Default::default()
    };
    RegisterClassW(&wc);
    let hwnd = match CreateWindowExW(
        WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT,
        class_name,
        w!("ScreenMarkerToolTip"),
        WS_POPUP,
        x, y, w, h,
        None, None, hinst, None,
    ) {
        Ok(h) => h,
        Err(_) => return,
    };
    TIP_HWND = hwnd.0 as usize;
    SetLayeredWindowAttributes(hwnd, COLORREF(0), 235, LWA_ALPHA);
    apply_round_region(hwnd, w, h);
    ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    UpdateWindow(hwnd);
}

/// 隐藏提示；连定时器一起撤掉，否则光标移开后还会补弹一次。
pub(crate) unsafe fn hide_tool_tip(hwnd: HWND) {
    let _ = KillTimer(hwnd, TIP_TIMER_ID);
    if TIP_HWND == 0 {
        return;
    }
    let tip = HWND(TIP_HWND as *mut _);
    TIP_HWND = 0;
    let _ = DestroyWindow(tip);
}

/// 首次运行的标记文件。故意放在 `%LOCALAPPDATA%\ScreenMarker\` 而不是注册表：
///   - exe 是免安装的，注册表里多一个键就多一处残留；
///   - 用户想再看一次时，直接删掉这个文件就行，不用教他改注册表。
pub(crate) fn hint_marker_path() -> Option<std::path::PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA")?;
    Some(
        std::path::PathBuf::from(base)
            .join("ScreenMarker")
            .join("first-run.seen"),
    )
}

pub(crate) fn hint_already_shown() -> bool {
    matches!(hint_marker_path(), Some(p) if p.exists())
}

pub(crate) fn mark_hint_shown() {
    if let Some(p) = hint_marker_path() {
        if let Some(dir) = p.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(&p, b"1");
    }
}

/// 开始亮相：只改窗口尺寸与绘制，**不碰画布、工具、穿透态**。
///
/// 为什么不去复用 toggle_expanded？因为那条路是真展开 —— 会顺手铺开全屏画布、
/// 关掉穿透态、把工具切成荧光笔、光标变荧光笔。为了「让人看一眼」而制造这些
/// 副作用，用户屏幕上会闪一层透明画布，反而是打扰。这里只做个视觉上的展开。
pub(crate) unsafe fn start_first_run_peek(hwnd: HWND) {
    if hint_already_shown() {
        return;
    }
    mark_hint_shown(); // 先记上，免得中途崩溃导致每次启动都来一遍

    PEEK = true;
    EXPANDED = true;
    HOVER_IDX = -1;
    hide_tool_tip(hwnd);

    let (w, h) = expanded_size();
    let main_r = main_icon_rect();
    // 收纳态窗口只有 52×52、图标画在正中，所以窗口中心就是图标中心
    let mut wr = RECT::default();
    GetWindowRect(hwnd, &mut wr);
    let cx = (wr.left + wr.right) / 2;
    let cy = (wr.top + wr.bottom) / 2;
    let x = cx - main_r.left - (main_r.right - main_r.left) / 2;
    let y = cy - main_r.top - (main_r.bottom - main_r.top) / 2;

    SetWindowPos(hwnd, HWND_TOPMOST, x, y, w, h, SWP_SHOWWINDOW);
    WIN_W = w;
    WIN_H = h;
    InvalidateRect(hwnd, None, true);

    // 先按收纳态的半透明亮相，再淡入到全不透明 —— 直接「啪」地铺开太生硬
    FADE_CUR = 180;
    InvalidateRect(hwnd, None, true);
    start_fade(hwnd, 255);
    SetTimer(hwnd, HINT_TIMER_ID, HINT_HOLD_MS, None);
}

/// 结束亮相：先淡出到收纳态的透明度，动画走完再缩回小图标。
pub(crate) unsafe fn end_first_run_peek(hwnd: HWND) {
    if !PEEK {
        return;
    }
    let _ = KillTimer(hwnd, HINT_TIMER_ID);
    FADE_COLLAPSE_AFTER = true;
    start_fade(hwnd, 180);
}

/// 立刻收干净、不带动画（亮相中途被点击/按键打断时用：
/// 那时候要马上算准窗口尺寸去做真展开，等不了淡出）。
pub(crate) unsafe fn peek_finish_now(hwnd: HWND) {
    if !PEEK {
        return;
    }
    PEEK = false;
    let _ = KillTimer(hwnd, HINT_TIMER_ID);
    let _ = KillTimer(hwnd, FADE_TIMER_ID);
    FADE_COLLAPSE_AFTER = false;
    FADE_CUR = 180;
    EXPANDED = false;
    HOVER_IDX = -1;
    hide_tool_tip(hwnd);

    let s = collapsed_size();
    let main_r = main_icon_rect();
    let mut wr = RECT::default();
    GetWindowRect(hwnd, &mut wr);
    let cx = wr.left + (main_r.left + main_r.right) / 2;
    let cy = wr.top + (main_r.top + main_r.bottom) / 2;

    SetWindowPos(hwnd, HWND_TOPMOST, cx - s / 2, cy - s / 2, s, s, SWP_SHOWWINDOW);
    FADE_CUR = 180;
    WIN_W = s;
    WIN_H = s;
    InvalidateRect(hwnd, None, true);
    // 缩回收纳态了：静置计时从这里开始
    idle_touch(hwnd);
}
