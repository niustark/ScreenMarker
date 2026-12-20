// 浮动工具条：GDI 自绘的双行面板。
//
// 上行：14 个绘制工具（图标自绘，见 icons.rs）
// 下行：铅笔主图标 | 颜色色块×7 | 粗细预览 | 撤回 清空 选择
//
// 线宽不再用 +/- 按钮，改成鼠标滚轮调节（见 hooks.rs 的滚轮分支）。
//
// 交互：
//   点工具 → 切工具并显示画布（关键：之前漏了这一步，导致「点了画不出来」）
//   点主图标 → 收纳 / 展开（收纳后只剩铅笔，半透明）
//   拖空白处 → 移动工具条（靠 WM_NCHITTEST 返回 HTCAPTION）
//   右键 → 展开态：收回主图标；收纳态：直接退出程序
//   右侧 Ctrl → 全局展开 / 收纳（见 hooks.rs）


use crate::canvas;
use crate::icons;
use crate::shape::*;

use std::cell::RefCell;
use std::ptr;
use std::rc::Rc;
use std::sync::{Mutex, OnceLock};

use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SetCapture, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent,
};
use windows::Win32::UI::WindowsAndMessaging::*;

// ---------- 子模块（按功能拆分） ----------
mod paint;
mod layout;
mod action;
mod tip;
pub(crate) use self::paint::*;
pub(crate) use self::layout::*;
pub(crate) use self::action::*;
pub(crate) use self::tip::*;


pub static mut TOOLBAR_STATE_PTR: usize = 0;
static mut TOOLBAR_CANVAS: usize = 0;
static mut TOOLBAR_HWND: usize = 0;
static mut EXPANDED: bool = false;
static mut SCALE: f32 = 1.0;
static mut WIN_W: i32 = 0;
static mut WIN_H: i32 = 0;

/// 亮相的淡入淡出：定时器逐帧改分层窗口的整体 alpha。
/// 收纳态本来就是 180，展开态是 255，所以淡入就是 180→255、淡出 255→180，
/// 两头都落在「正常值」上，动画结束不会有一下亮度跳变。
const FADE_TIMER_ID: usize = 0x52;
const FADE_STEP_MS: u32 = 16;
const FADE_STEP_ALPHA: i32 = 12;
static mut FADE_CUR: i32 = 180;
static mut FADE_TARGET: i32 = 180;
/// 淡出结束后要不要真的缩回收纳图标（亮相的退场靠这个衔接）
static mut FADE_COLLAPSE_AFTER: bool = false;
/// 淡出到全透明之后要不要真的把窗口藏起来（收纳态静置自动隐藏靠这个）
static mut FADE_HIDE_AFTER: bool = false;

// ---------- 收纳态静置自动隐藏 ----------
//
// 收纳成小图标后如果长时间没人碰，图标就一直占着屏幕一角；用户想要的是
// 「不用的时候彻底让开，要用的时候一按右 Ctrl 就回来」。
// 做法：收纳态起一个轻量定时器（2 秒一跳，只在收纳态存在），
// 超过 IDLE_HIDE_MS 没有鼠标经过 / 点击就淡出到全透明再 SW_HIDE。
// 隐藏后不响应任何鼠标（全透明的分层窗口仍会吃掉点击，必须真的藏起来），
// 只有右 Ctrl / 再次双击 exe 才能唤醒。
const IDLE_TIMER_ID: usize = 0x54;
const IDLE_CHECK_MS: u32 = 2000;
/// 收纳态静置多久后自动隐藏
pub(crate) const IDLE_HIDE_MS: u64 = 30_000;
/// 当前是不是「静置隐藏」状态（窗口 SW_HIDE）
pub(crate) static mut HIDDEN_BY_IDLE: bool = false;

// 渲染内容签名：尺寸或「状态」变化时才会重画 paint_content，否则直接复用
// 已缓存的 4x 位图。悬停不进签名 —— 换格时只重画受影响的那两格。
// 元组 = (展开?, tool 判别, 颜色, 线宽*100, 逻辑宽, 逻辑高)
static mut TB_SIG: (u8, u8, u32, i32, i32, i32) = (0, 0, 0, 0, 0, 0);

/// 缓存位图里当前画着的悬停项（-2 = 未知，需要整块重画对齐）
static mut TB_HOVER_DRAWN: i32 = -2;

/// 当前鼠标悬停的按钮在 layout() 里的下标（-1 = 没有）。
/// 官网演示页里悬停会让按钮变红边 + 红图标，这里保持同样的反馈。
static mut HOVER_IDX: i32 = -1;

// ---------- 绘制 ----------

// ---------- 工具按钮悬停说明 ----------
//
// 与收纳态那个已删除的气泡不同：这里是展开后逐个按钮讲功能。
// 提示窗口带 WS_EX_TRANSPARENT，鼠标事件全部穿透给下面的工具条，
// 不会挡住点击、也不会抢焦点；380ms 延时避免光标扫过时乱弹。

unsafe extern "system" fn tip_wndproc(
    hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            let mut rc = RECT::default();
            GetClientRect(hwnd, &mut rc);

            let bg = CreateSolidBrush(c(0x24, 0x24, 0x27));
            FillRect(hdc, &rc, bg);
            DeleteObject(HGDIOBJ(bg.0));

            let fs = ((12.0 * SCALE) as i32).max(11);
            let font = CreateFontW(
                -fs, 0, 0, 0, 400, 0, 0, 0,
                DEFAULT_CHARSET.0 as u32, 0, 0, 0, 0,
                w!("Microsoft YaHei"),
            );
            let old_font = SelectObject(hdc, HGDIOBJ(font.0));
            SetBkMode(hdc, TRANSPARENT);
            SetTextColor(hdc, c(0xFF, 0xFF, 0xFF));
            let mut wide: Vec<u16> = TIP_TEXT.encode_utf16().collect();
            wide.push(0);
            let pad = (10.0 * SCALE) as i32;
            let mut rr = rc;
            rr.left += pad;
            rr.right -= pad;
            rr.top += (5.0 * SCALE) as i32;
            rr.bottom -= (5.0 * SCALE) as i32;
            DrawTextW(hdc, &mut wide, &mut rr, DT_CENTER | DT_VCENTER | DT_WORDBREAK);
            SelectObject(hdc, old_font);
            DeleteObject(HGDIOBJ(font.0));

            EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

// ---------- 首次启动的一次性「亮相」 ----------
//
// 收纳态的悬停气泡删掉之后，新用户第一次只看到一个小图标，未必知道能点。
// 与其加文字提示，不如让它自己展示一次：首次启动时展开成完整面板停两秒再缩回去。
// 相比气泡的好处是「用形态本身说话」——不用读字就知道这是个工具条、在哪儿、长什么样。

/// 开始一段淡入淡出：记下终点，交给定时器逐帧推进。
unsafe fn start_fade(hwnd: HWND, target: i32) {
    FADE_TARGET = target.clamp(0, 255);
    if FADE_CUR == FADE_TARGET {
        // 已经在终点了，直接收尾，别留一个空转的定时器
        finish_fade(hwnd);
        return;
    }
    SetTimer(hwnd, FADE_TIMER_ID, FADE_STEP_MS, None);
}

/// 推进一帧（由 WM_TIMER 调）。到头了就收尾。
unsafe fn step_fade(hwnd: HWND) {
    let diff = FADE_TARGET - FADE_CUR;
    if diff.abs() <= FADE_STEP_ALPHA {
        FADE_CUR = FADE_TARGET;
    } else if diff > 0 {
        FADE_CUR += FADE_STEP_ALPHA;
    } else {
        FADE_CUR -= FADE_STEP_ALPHA;
    }
    // 整体透明度改了，直接把已渲染好的位图重新提交一次（不必重画面板）
    present_layer(hwnd);
    if FADE_CUR == FADE_TARGET {
        finish_fade(hwnd);
    }
}

/// 一段淡入淡出结束：停表，并按需把亮相真正缩回收纳图标。
unsafe fn finish_fade(hwnd: HWND) {
    let _ = KillTimer(hwnd, FADE_TIMER_ID);
    if FADE_HIDE_AFTER {
        // 淡到全透明了：真正藏起来，鼠标事件从此不再落到这块区域
        FADE_HIDE_AFTER = false;
        HIDDEN_BY_IDLE = true;
        FADE_CUR = 0;
        idle_stop(hwnd);
        let _ = ShowWindow(hwnd, SW_HIDE);
        return;
    }
    if FADE_COLLAPSE_AFTER {
        FADE_COLLAPSE_AFTER = false;
        peek_finish_now(hwnd);
        // 亮相到点自动缩回收纳图标 —— 这也是一次「收纳」，同样要把大块内存还回去
        release_idle_memory();
    }
}

/// 收进主图标（或自动缩回收纳态）之后统一在这里还内存。
///
/// 此时画面已经提交给合成器，画布不再需要重绘：
///   · 整屏帧缓冲（3072×1728 ≈ 20MB）—— 展开时 repaint() 会按需重建，几十毫秒
///   · 放大镜底片（≈5MB）—— 只在图上没有放大镜时才丢，有的话它是镜内显示的内容
///   · 最后把工作集页换出，任务管理器上的数字立刻掉一截（和按 Esc 退出的观感一致）
unsafe fn release_idle_memory() {
    let canvas = HWND(TOOLBAR_CANVAS as *mut _);
    if canvas.is_invalid() || !IsWindowVisible(canvas).as_bool() {
        // 画布根本没显示（整体退出标注那条路），canvas 那边已经自己释放过了
        return;
    }
    canvas::release_idle_memory();
}

// ---------- 窗口过程 ----------

unsafe extern "system" fn toolbar_wndproc(
    hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM,
) -> LRESULT {
    let state_ptr = TOOLBAR_STATE_PTR as *const RefCell<AppState>;
    match msg {
        WM_TIMER if wparam.0 == HINT_TIMER_ID => {
            // 亮相时间到：淡出后缩回收纳图标
            end_first_run_peek(hwnd);
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == FADE_TIMER_ID => {
            step_fade(hwnd);
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == IDLE_TIMER_ID => {
            // 收纳态静置检查：到点了就淡出藏起来
            idle_tick(hwnd);
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == TIP_TIMER_ID => {
            // 延时到点：光标仍停在原按钮上才弹，快速划过时 HOVER_IDX 变化会撤掉定时器
            let _ = KillTimer(hwnd, TIP_TIMER_ID);
            let idx = HOVER_IDX;
            if idx >= 0 && EXPANDED && !PEEK {
                let items = &layout_cached(SCALE).items;
                if let Some((_, act)) = items.get(idx as usize) {
                    if let Some(text) = tip_for_action(*act) {
                        let mut p = POINT::default();
                        GetCursorPos(&mut p);
                        show_tool_tip(text, p);
                    }
                }
            }
            LRESULT(0)
        }
        // 后台线程查完版本：布局里多了一条横幅，重排窗口并重绘
        crate::update::WM_APP_UPDATE => {
            shrink_after_update(hwnd);
            LRESULT(0)
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            // 真正的绘制走「4x 超采样 → 分层位图 → UpdateLayeredWindow」，
            // 窗口 DC 只用来 BeginPaint/EndPaint 配平消息
            let _hdc = BeginPaint(hwnd, &mut ps);
            let mut rc = RECT::default();
            GetClientRect(hwnd, &mut rc);
            let w = (rc.right - rc.left).max(1);
            let h = (rc.bottom - rc.top).max(1);

            // GDI 画线画圆都是硬边的。先把整个工具条按 4 倍尺寸画到内存位图，
            // 再用 HALFTONE 平均采样缩回原尺寸 —— 等于手工做了抗锯齿，
            // 图标边缘和小数字都不会再有锯齿。
            const SS: i32 = 3;
            let screen = GetDC(None);
            let mdc = ss_surface(screen, w * SS, h * SS);
            // 状态签名：仅当尺寸或 tool/color/width 变化才重画内容，
            // 否则直接复用已缓存的 4x 位图，避免每次 WM_PAINT 重光栅化所有按钮。
            let sig = if state_ptr.is_null() {
                (crate::update::has_update() as u8, 0u8, 0u32, 0i32, w, h)
            } else {
                let st = (*state_ptr).borrow();
                (
                    // 第 0 位 = 展开态，第 1 位 = 有新版本横幅。
                    // 横幅出现 / 消失必须让签名变化，否则会一直复用旧位图。
                    (EXPANDED as u8) | ((crate::update::has_update() as u8) << 1),
                    tool_id(st.tool),
                    st.color.0,
                    (st.width * 100.0) as i32,
                    w,
                    h,
                )
            };
            if unsafe { TB_SIG } != sig || unsafe { TB_HOVER_DRAWN } == -2 {
                paint_content(mdc, rect(0, 0, w * SS, h * SS), SCALE * SS as f32, state_ptr);
                TB_SIG = sig;
                TB_HOVER_DRAWN = HOVER_IDX;
            } else if unsafe { TB_HOVER_DRAWN } != HOVER_IDX && EXPANDED {
                // 只有悬停项变了：补画旧格 + 新格，其余像素原样复用
                let old = unsafe { TB_HOVER_DRAWN };
                let cells = [old, HOVER_IDX];
                repaint_cells(mdc, rect(0, 0, w * SS, h * SS), SCALE * SS as f32, state_ptr, &cells);
                TB_HOVER_DRAWN = HOVER_IDX;
            }
            // 缩到原尺寸后放进带 alpha 的分层位图，圆角按覆盖率算 alpha，
            // 再由 UpdateLayeredWindow 提交（SetWindowRgn 的圆角是硬边的）
            let layer = layer_surface(w, h);
            if !layer.is_invalid() {
                let old_mode = SetStretchBltMode(layer, HALFTONE);
                let _ = SetBrushOrgEx(layer, 0, 0, None);
                let _ = StretchBlt(layer, 0, 0, w, h, mdc, 0, 0, w * SS, h * SS, SRCCOPY);
                SetStretchBltMode(layer, STRETCH_BLT_MODE(old_mode));
                round_mask(w, h, window_radius(w, h));
                present_layer(hwnd);
            }
            ReleaseDC(None, screen);

            EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_SETCURSOR => {
            // 擦除光标只在画布上用：指针移到工具条上要立刻恢复箭头，
            // 否则会残留一把橡皮擦悬在按钮上
            if let Ok(a) = LoadCursorW(None, IDC_ARROW) {
                SetCursor(a);
            }
            LRESULT(1)
        }
        WM_NCHITTEST => {
            // 按钮区域算客户区（可点击），其余当标题栏（可拖动窗口）
            let sx = (lparam.0 & 0xFFFF) as i16 as i32;
            let sy = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            let mut pt = POINT { x: sx, y: sy };
            ScreenToClient(hwnd, &mut pt);
            if EXPANDED {
                let items = &layout_cached(SCALE).items;
                for &(r, act) in items.iter() {
                    // 分隔线不算可点区域，否则这一小条会拖不动工具条
                    if act != Action::Separator && hit(&r, pt.x, pt.y) {
                        return LRESULT(HTCLIENT as isize);
                    }
                }
            } else if pt.x >= 0 && pt.y >= 0 && pt.x < collapsed_size() && pt.y < collapsed_size()
            {
                // 收纳态整块都能点（点它 = 展开）
                return LRESULT(HTCLIENT as isize);
            }
            LRESULT(HTCAPTION as isize)
        }
        WM_NCMOUSEMOVE_ => {
            hide_tool_tip(hwnd);
            if HOVER_IDX != -1 {
                HOVER_IDX = -1;
                InvalidateRect(hwnd, None, false);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_MOUSELEAVE => {
            // 鼠标移出工具条 → 撤掉悬停高亮和说明（收纳态没有高亮，走空转）
            hide_tool_tip(hwnd);
            if HOVER_IDX != -1 {
                HOVER_IDX = -1;
                InvalidateRect(hwnd, None, false);
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            crate::hooks::note_our_window_clicked();
            // 点图标也算「有人在用」，先把静置计时拨回来
            if !HIDDEN_BY_IDLE {
                idle_touch(hwnd);
            }
            hide_tool_tip(hwnd);
            if PEEK {
                // 亮相这两秒里被点到，说明用户就是要打开它：先缩回再走真展开，
                // 这一下点击整体吃掉（不然抬起会落到光标底下的按钮上）。
                PEEK_SWALLOW_UP = true;
                peek_finish_now(hwnd);
                if !state_ptr.is_null() {
                    toggle_expanded(hwnd);
                }
                return LRESULT(0);
            }
            if !EXPANDED {
                // 收纳态的主图标既能拖走、也能点开：先记下按下位置，
                // 松手时再看是「拖过」还是「只是点了一下」
                ICON_DOWN = true;
                ICON_DRAG = false;
                let mut pt = POINT::default();
                GetCursorPos(&mut pt);
                ICON_P0 = (pt.x, pt.y);
                let mut wr = RECT::default();
                GetWindowRect(hwnd, &mut wr);
                WIN_P0 = (wr.left, wr.top);
                SetCapture(hwnd);
                return LRESULT(0);
            }
            if state_ptr.is_null() {
                return LRESULT(0);
            }
            let x = (lparam.0 & 0xFFFF) as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            let items = &layout_cached(SCALE).items;
            let hit_sl = items
                .iter()
                .find(|(r, a)| *a == Action::Slider && hit(r, x, y))
                .map(|(r, _)| *r);
            if let Some(r) = hit_sl {
                SLIDING = true;
                SetCapture(hwnd);
                // 点哪跳哪：一按下就直接对齐到鼠标位置
                slider_apply(hwnd, r, x, state_ptr);
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            // 追踪「移出」，展开态用来撤掉悬停高亮。
            let mut tme = TRACKMOUSEEVENT {
                cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: hwnd,
                dwHoverTime: 0,
            };
            let _ = TrackMouseEvent(&mut tme);
            // 鼠标在图标上动 = 有人在用，静置计时从这一刻重新算
            if !EXPANDED && !HIDDEN_BY_IDLE {
                idle_touch(hwnd);
            }
            if EXPANDED && !PEEK && !ICON_DOWN && !SLIDING {
                // 和官网一致：鼠标压在哪个按钮上，哪个按钮就变红边 + 红图标。
                // 只在「索引变化」时失效重绘，签名缓存会挡掉同一按钮内的重复刷新。
                let x = (lparam.0 & 0xFFFF) as i16 as i32;
                let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                let items = &layout_cached(SCALE).items;
                let idx = items
                    .iter()
                    .position(|(r, a)| *a != Action::Separator && hit(r, x, y))
                    .map(|i| i as i32)
                    .unwrap_or(-1);
                if idx != HOVER_IDX {
                    HOVER_IDX = idx;
                    InvalidateRect(hwnd, None, false);
                    // 悬停说明延时弹出；换按钮 / 移到空白处都先撤掉旧的
                    let _ = KillTimer(hwnd, TIP_TIMER_ID);
                    if idx >= 0 && tip_for_action(
                        layout_cached(SCALE).items[idx as usize].1,
                    ).is_some() {
                        SetTimer(hwnd, TIP_TIMER_ID, TIP_DELAY_MS, None);
                    } else {
                        hide_tool_tip(hwnd);
                    }
                }
            }
            if ICON_DOWN {
                let mut pt = POINT::default();
                GetCursorPos(&mut pt);
                let dx = pt.x - ICON_P0.0;
                let dy = pt.y - ICON_P0.1;
                // 4px 以内当误触，避免手抖把「点开」判成「拖动」
                if !ICON_DRAG && dx.abs() + dy.abs() > 4 {
                    ICON_DRAG = true;
                }
                if ICON_DRAG {
                    SetWindowPos(
                        hwnd,
                        HWND_TOPMOST,
                        WIN_P0.0 + dx,
                        WIN_P0.1 + dy,
                        0,
                        0,
                        SWP_NOSIZE | SWP_NOACTIVATE,
                    );
                }
                return LRESULT(0);
            }
            if SLIDING && !state_ptr.is_null() {
                let x = (lparam.0 & 0xFFFF) as i16 as i32;
                let items = &layout_cached(SCALE).items;
                if let Some((r, _)) = items.iter().find(|(_, a)| *a == Action::Slider) {
                    let r = *r;
                    slider_apply(hwnd, r, x, state_ptr);
                }
            }
            LRESULT(0)
        }
        WM_CAPTURECHANGED => {
            SLIDING = false;
            ICON_DOWN = false;
            ICON_DRAG = false;
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            if PEEK_SWALLOW_UP {
                PEEK_SWALLOW_UP = false;
                return LRESULT(0);
            }
            if ICON_DOWN {
                let dragged = ICON_DRAG;
                ICON_DOWN = false;
                ICON_DRAG = false;
                let _ = ReleaseCapture();
                // 只是点了一下（没拖动）= 展开工具条
                if !dragged && !state_ptr.is_null() {
                    apply_action(hwnd, Action::Main, state_ptr);
                }
                return LRESULT(0);
            }
            crate::dbg::log("toolbar 收到抬起");
            // 拖滑块松手：只结束拖动，不要再当成点击去触发别的按钮
            if SLIDING {
                SLIDING = false;
                let _ = ReleaseCapture();
                InvalidateRect(hwnd, None, true);
                return LRESULT(0);
            }
            if state_ptr.is_null() {
                return LRESULT(0);
            }
            let x = (lparam.0 & 0xFFFF) as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;

            let act = if !EXPANDED {
                if x >= 0 && y >= 0 && x < collapsed_size() && y < collapsed_size() {
                    Some(Action::Main)
                } else {
                    None
                }
            } else {
                let items = &layout_cached(SCALE).items;
                items
                    .iter()
                    .find(|(r, _)| hit(r, x, y))
                    .map(|(_, a)| *a)
            };

            if let Some(a) = act {
                crate::dbg::logf!("工具条点击 x={x} y={y} act={a:?}");
                apply_action(hwnd, a, state_ptr);
            }
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            crate::hooks::note_our_window_clicked();
            if !HIDDEN_BY_IDLE {
                idle_touch(hwnd);
            }
            if PEEK {
                // 亮相期间右键＝「我不想看」，收回去完事，不要顺手退出程序
                end_first_run_peek(hwnd);
                return LRESULT(0);
            }
            // 右键不再弹菜单：
            //   展开态 → 收回主图标（和点主图标一个效果）
            //   收纳态 → 直接退出程序
            if EXPANDED {
                collapse_to_icon();
            } else {
                PostQuitMessage(0);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            ss_release();
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

pub struct Toolbar {
    hwnd: HWND,
}

impl Toolbar {
    pub fn new(
        hinstance: HINSTANCE,
        state: Rc<RefCell<AppState>>,
        canvas_hwnd: HWND,
    ) -> Result<Self> {
        unsafe {
            let dpi = crate::canvas::screen_dpi();
            SCALE = (dpi as f32 / 96.0).clamp(1.0, 2.5) * UI_TUNE;

            let class_name = w!("ScreenMarkerToolbar");
            let wc = WNDCLASSW {
                lpfnWndProc: Some(toolbar_wndproc),
                hInstance: hinstance,
                hbrBackground: HBRUSH(ptr::null_mut()),
                hIcon: crate::appicon::shared(),

                lpszClassName: class_name,
                ..Default::default()
            };
            RegisterClassW(&wc);

            TOOLBAR_STATE_PTR = Rc::as_ptr(&state) as *const RefCell<AppState> as usize;
            TOOLBAR_CANVAS = canvas_hwnd.0 as usize;

            // 启动时处于收纳态：只显示一个半透明主图标，用户点它才展开工具条。
            let s = collapsed_size();
            WIN_W = s;
            WIN_H = s;

            // 初始位置：画布所在那块屏的下方中间
            let (bx, by, bw, bh) = crate::canvas::screen_bounds();
            let x = bx + (bw - s) / 2;
            let y = by + bh - s - (60.0 * SCALE) as i32;

            let hwnd = CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                class_name,
                w!("ScreenMarkerToolbar"),
                WS_POPUP,
                x,
                y,
                s,
                s,
                None,
                None,
                hinstance,
                None,
            )?;
            TOOLBAR_HWND = hwnd.0 as usize;
            // 收纳态半透明（与 toggle_expanded 收起时一致）
            FADE_CUR = 180;
            FADE_TARGET = 180;

            ShowWindow(hwnd, SW_SHOW);
            SetWindowPos(
                hwnd,
                HWND_TOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
            );
            InvalidateRect(hwnd, None, true);

            // 首次运行：展开亮相两秒再缩回去（之后永不再来）
            start_first_run_peek(hwnd);
            // 直接把静置计时开起来：若上面走了亮相，idle_touch 会自己让路，
            // 等缩回收纳态时再重新起表
            idle_touch(hwnd);

            Ok(Toolbar { hwnd })
        }
    }

    pub fn hwnd(&self) -> HWND {
        self.hwnd
    }
}
