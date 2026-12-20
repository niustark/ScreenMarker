// toolbar::action —— 从 toolbar.rs 拆出的 action 部分。
use super::*;

/// 正在拖动滑块（滑块要跨出按钮区域，必须靠 SetCapture 才能跟住鼠标）
pub(crate) static mut SLIDING: bool = false;

/// 收纳态：按在主图标上、可能是在拖它 / 也可能只是点一下展开
pub(crate) static mut ICON_DOWN: bool = false;
pub(crate) static mut ICON_DRAG: bool = false;
pub(crate) static mut ICON_P0: (i32, i32) = (0, 0);
pub(crate) static mut WIN_P0: (i32, i32) = (0, 0);

// ---------- 收纳态静置自动隐藏 ----------

/// 静置计时是否已经开着（避免每毫米鼠标移动都 SetTimer/KillTimer）
static mut IDLE_ARMED: bool = false;
/// 上一次「有人在用」的时刻
static mut IDLE_LAST: Option<std::time::Instant> = None;

/// 收纳态里发生了「人在用」的动作（鼠标经过 / 点击 / 拖图标）：计时拨回零点。
/// 展开态和亮相态不需要隐藏，顺手把定时器撤掉。
pub(crate) unsafe fn idle_touch(hwnd: HWND) {
    if EXPANDED || PEEK || HIDDEN_BY_IDLE {
        idle_stop(hwnd);
        return;
    }
    IDLE_LAST = Some(std::time::Instant::now());
    if IDLE_ARMED {
        return;
    }
    SetTimer(hwnd, IDLE_TIMER_ID, IDLE_CHECK_MS, None);
    IDLE_ARMED = true;
}

pub(crate) unsafe fn idle_stop(hwnd: HWND) {
    if IDLE_ARMED {
        let _ = KillTimer(hwnd, IDLE_TIMER_ID);
        IDLE_ARMED = false;
    }
}

/// 定时器到点：静置够久就把工具条淡出并藏起来
pub(crate) unsafe fn idle_tick(hwnd: HWND) {
    // 展开 / 亮相 / 正在拖 / 已经藏起来了 —— 都不该在这个纹理上隐藏
    if EXPANDED || PEEK || HIDDEN_BY_IDLE || ICON_DOWN || SLIDING {
        idle_stop(hwnd);
        return;
    }
    let idle_ms = match IDLE_LAST {
        Some(t) => t.elapsed().as_millis() as u64,
        // 没记过起点（理论上不会）就当刚开始计时，别立刻消失
        None => {
            IDLE_LAST = Some(std::time::Instant::now());
            return;
        }
    };
    if idle_ms < IDLE_HIDE_MS {
        return;
    }
    // 光标还压在图标上、只是没动（比如正盯着屏幕）—— 不算「没人用」
    if cursor_over(hwnd) {
        IDLE_LAST = Some(std::time::Instant::now());
        return;
    }
    idle_stop(hwnd);
    hide_tool_tip(hwnd);
    crate::dbg::log("工具条静置自动隐藏");
    FADE_HIDE_AFTER = true;
    start_fade(hwnd, 0);
}

unsafe fn cursor_over(hwnd: HWND) -> bool {
    let mut pt = POINT::default();
    if GetCursorPos(&mut pt).is_err() {
        return false;
    }
    let mut wr = RECT::default();
    if GetWindowRect(hwnd, &mut wr).is_err() {
        return false;
    }
    pt.x >= wr.left && pt.x < wr.right && pt.y >= wr.top && pt.y < wr.bottom
}

/// 从「静置隐藏」里亮回来（回到收纳态，透明度也复位）。
/// 返回调用前是否真的处于隐藏状态 —— 调用方据此决定怎么继续。
pub(crate) unsafe fn wake_from_idle(hwnd: HWND) -> bool {
    if !HIDDEN_BY_IDLE {
        return false;
    }
    HIDDEN_BY_IDLE = false;
    FADE_HIDE_AFTER = false;
    FADE_CUR = 180;
    FADE_TARGET = 180;
    let s = collapsed_size();
    WIN_W = s;
    WIN_H = s;
    // 位置沿用隐藏前的（用户拖到哪儿就回哪儿），只要露出来
    SetWindowPos(
        hwnd,
        HWND_TOPMOST,
        0,
        0,
        0,
        0,
        SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
    );
    InvalidateRect(hwnd, None, true);
    idle_touch(hwnd);
    crate::dbg::log("工具条静置唤醒");
    true
}


pub(crate) unsafe fn apply_action(hwnd: HWND, act: Action, state_ptr: *const RefCell<AppState>) {    let canvas_hwnd = HWND(TOOLBAR_CANVAS as *mut _);
    // 用户已经在点工具条了：还没到点的「右 Ctrl 延迟收起」作废，
    // 否则刚选好工具 360ms 后工具条会自己收起来
    canvas::cancel_collapse_timer();
    match act {
        Action::Tool(t) => {
            // 切工具前先把半截折线收掉，免得它一直挂在画面上
            canvas::finalize_pending();
            // 正在写的文字框必须先显式提交：工具条是 NOACTIVATE，点它不会让
            // 输入框失焦（收不到 WM_KILLFOCUS），不关的话输入框会一直留在屏幕上，
            // 它对应的那条 Text 图元也还是空字符串 —— 用户看到的就是「切了工具，
            // 屏幕上多出一个空文字框」。水印框仍走下面的 cancel 分支。
            crate::textedit::commit_text_open();
            let prev_tool = (*state_ptr).borrow().tool;
            // 水印按钮是「开关」，不是普通工具：
            //   没开 → 打开并弹框（预填上次文字）
            //   已开 → 一键关掉：删水印、回选择、按钮熄灭
            // 以前「再点一次」被当成「重新弹框」，退出水印只能靠清空文字回车，
            // 太绕；现在点一下就退出，想改文字关掉后再点开即可。
            if t == Tool::Watermark && prev_tool == Tool::Watermark {
                canvas::close_watermark();
                return;
            }
            let tool = {
                let mut st = (*state_ptr).borrow_mut();
                // 再点一次同一个工具 = 退出该工具 → 回到「选择/编辑」，
                // 画好的内容留在屏幕上，可以接着拖动/改大小（不再整体隐藏）。
                st.tool = if st.tool == t { Tool::Select } else { t };
                st.tool
            };
            // 从水印切走：文字输入框要立刻关掉，且不能把没确认的内容铺成水印。
            // 工具条是 NOACTIVATE 窗口，点它不会让输入框失焦，所以必须显式关。
            if prev_tool == Tool::Watermark && tool != Tool::Watermark {
                crate::textedit::cancel_watermark_open();
            }
            // 兜底：把「内容为空」的文字图元扫掉。提交失败、输入框被异常销毁
            // 等路径会留下一条 text 为空的 Text，选中时照样画虚线框和手柄，
            // 看着就像一个多出来的空文字框。
            canvas::drop_empty_text();
            // 切到另一个绘制工具 = 开始画新东西，上一张图的「生成即选中」
            // 编辑态到此结束。否则在新工具里点中旧图元会被当成「拖走旧图元」，
            // 连画一个压在它上面的新图形都做不到。
            // 回到 Select / None 要保留选中：那正是「再点一次当前工具」进入
            // 编辑态的路径，用户就是冲着刚画好的那个图元去的。
            if tool != Tool::Select && tool != Tool::None {
                canvas::select_none();
            }
            if !canvas_hwnd.is_invalid() && tool != Tool::None {
                canvas::show_canvas(canvas_hwnd);
                raise_above_canvas(hwnd);
            }
            // 只要不是回到「选择/空」，就说明用户要开始新一轮标注了：
            // 关闭穿透态，画布重新接收鼠标。回到 Select/None 时保持穿透，
            // 让画完的图案可点选、空白区继续穿透。
            if tool != Tool::Select && tool != Tool::None {
                canvas::set_click_through(false);
            }
            // 光标跟着工具走：擦除工具要用半透明橡皮擦的样子
            crate::cursor::apply(tool);
            // 水印没有位置概念，点工具就直接问「写什么字」
            if tool == Tool::Watermark {
                canvas::edit_watermark();
            }
        }
        Action::Main => {
            toggle_expanded(hwnd);
        }
        Action::Update => {
            // 只打开浏览器，不在这里做任何「下载 / 替换」动作
            crate::update::open_download_page();
            // 点完就收回主图标：画布随之隐藏 / 穿透，浏览器立刻可点。
            // 不收回的话全屏画布会盖在浏览器上，用户「点不动」。
            collapse_to_icon();
            return;
        }
        Action::ColorIdx(i) => {
            // 只有真的会改到已画图元（序号 / 水印）时才记一步，单纯换色留到下一笔
            canvas::mark_style();
            (*state_ptr).borrow_mut().color = PALETTE[i];
            // 水印铺满全屏、序号是「当前样式」：改颜色要立刻作用到它们身上
            canvas::sync_watermark();
            canvas::sync_number();
        }
        Action::WidthPreview => {} // 只显示，不响应点击
        Action::Slider => {}       // 拖动逻辑在 WM_LBUTTONDOWN/MOUSEMOVE 里
        Action::Separator => {}    // 分隔线只用来分组
        Action::Undo => {
            // 没东西可撤时静默忽略（无历史时按一下不该有任何副作用）
            canvas::undo_last();
        }
        Action::Redo => {
            canvas::redo_last();
        }
        Action::Clear => {
            let mut st = (*state_ptr).borrow_mut();
            // 清屏也能撤销回来
            crate::history::push(&st);
            st.shapes.clear();
            st.number_counter = 0;
            drop(st);
            canvas::reset_shape_indices();
            // 图元清光了，放大镜底片也放掉
            canvas::drop_snapshot();
        }
    }
    // 点主图标 = 刚收进主图标，画面已经提交过了，别再整屏重绘一次：
    // repaint_global → repaint → ensure_frame 会把刚 release_frame() 掉的
    // 20MB 帧缓冲立刻重建回来，于是"收纳后内存没降"。
    // （收起分支里如果切了 tool，自己已经重绘过一次，不需要这里补。）
    if !canvas_hwnd.is_invalid() && !matches!(act, Action::Main) {
        canvas::repaint_global();
    }
    InvalidateRect(hwnd, None, true);
}

/// 横幅出现 / 消失后按新高度重排窗口。
/// 收纳态是固定的小方块（红点画在图标上），尺寸不变，不用动。
///
/// 关键：**窗口往下长，而不是往上缩**。横幅在顶部，如果按左上角为锚点，
/// 高度一变两行按钮就整体上下跳一截（用户看到的就是「工具条自己往上走了」）。
/// 这里用底边作锚点：底边不动，按钮原地不动，只有顶部多出 / 少掉一条横幅。
pub(crate) unsafe fn shrink_after_update(hwnd: HWND) {
    if EXPANDED {
        let mut wr = RECT::default();
        GetWindowRect(hwnd, &mut wr);
        let (w, h) = expanded_size();
        let old_h = wr.bottom - wr.top;
        let y = wr.top + (old_h - h);
        SetWindowPos(hwnd, HWND_TOPMOST, wr.left, y, w, h, SWP_NOACTIVATE);
        WIN_W = w;
        WIN_H = h;
    }
    InvalidateRect(hwnd, None, true);
}

/// 让工具条重新浮到画布上面（两者都是 TOPMOST，后设置的在上）
pub(crate) unsafe fn raise_above_canvas(hwnd: HWND) {
    SetWindowPos(
        hwnd,
        HWND_TOPMOST,
        0,
        0,
        0,
        0,
        SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
    );
}

/// 按「画布当前所在显示器」的 DPI 重算界面缩放。
/// 换屏时调用：4K 125% 和 1080P 100% 的按钮尺寸不一样，跟着屏走才不会一边大一边小。
pub(crate) unsafe fn refresh_scale() {
    let dpi = crate::canvas::screen_dpi() as f32;
    SCALE = (dpi / 96.0).clamp(1.0, 2.5) * UI_TUNE;
}

pub(crate) unsafe fn toggle_expanded(hwnd: HWND) {
    // 亮相途中被要求切换（按右 Ctrl、点图标、外部唤醒）：
    // 先把亮相收干净 —— 它会把自己算成收纳态缩回去，
    // 于是下面这句「取反」正好变成一次货真价实的展开，锚点也算得准。
    if PEEK {
        peek_finish_now(hwnd);
    }
    // 静置隐藏中按右 Ctrl（或再次双击 exe）：先把图标亮回来，
    // 下面「取反」就是一次正常的收纳态→展开，和平时手感一致。
    wake_from_idle(hwnd);
    // 切换状态后鼠标位置的含义全变了，旧的悬停索引和说明都不能带过去
    HOVER_IDX = -1;
    hide_tool_tip(hwnd);

    // 从收纳态展开时，先把画布和工具条一起搬到「光标所在的那块屏」：
    // 用户在副屏按右 Ctrl，工具条和画布就该出现在副屏，
    // 而不是留在主屏等他自己找过去。
    if !EXPANDED {
        let canvas_hwnd = HWND(TOOLBAR_CANVAS as *mut _);
        if !canvas_hwnd.is_invalid() && canvas::sync_screen_to_cursor(canvas_hwnd) {
            // 换屏后 DPI 可能不同（4K 125% + 1080P 100% 这种组合很常见）
            refresh_scale();
            let mut pt = POINT::default();
            GetCursorPos(&mut pt);
            let (mx, my, mw, mh) = canvas::screen_bounds();
            let s = collapsed_size();
            let nx = (pt.x - s / 2).clamp(mx, (mx + mw - s).max(mx));
            let ny = (pt.y - s / 2).clamp(my, (my + mh - s).max(my));
            SetWindowPos(hwnd, HWND_TOPMOST, nx, ny, s, s, SWP_NOACTIVATE);
        }
    }
    let mut wr = RECT::default();
    GetWindowRect(hwnd, &mut wr);

    // 展开 / 收纳统一用「面板左下角 = 主图标那一格的左下角」来定位：
    //   展开 —— 图标左边缘不动，面板向右、向上长出来
    //   收纳 —— 面板右下往上收，图标回到面板左下角
    // 两者互为逆操作，图标永远贴在原来面板的底边。
    //
    // 之前是「主图标中心 + 布局偏移」反推窗口原点，而横幅在不在会让布局整体
    // 下移 / 回位，点完提示（横幅消失）后再收，算出来的位置就比实际图标高一截，
    // 于是图标从任务栏边上飘起来。改用窗口自身的左边 / 底边当锚点，跟布局无关。
    EXPANDED = !EXPANDED;
    if EXPANDED {
        let (w, h) = expanded_size();
        // 面板比图标大一圈，有横幅时更高：贴着屏幕边上的图标展开后，
        // 面板会有一截跑到屏幕外（横幅正好被切掉）。夹一下保证整块都在屏内。
        let (mx, my, mw, mh) = canvas::screen_bounds();
        let nx = wr.left.clamp(mx, (mx + mw - w).max(mx));
        let ny = (wr.bottom - h).clamp(my, (my + mh - h).max(my));
        SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            nx,
            ny,
            w,
            h,
            SWP_SHOWWINDOW,
        );
        FADE_CUR = 255;
        WIN_W = w;
        WIN_H = h;
        // 展开着的时候不隐藏
        idle_stop(hwnd);

        // 展开 = 用户要重新开始标注：关闭穿透态，画布重新接收鼠标。
        // 穿透态下空格已不再能展开工具条，唯一入口就是点主图标，
        // 所以这里必须把穿透态关掉，否则展开后画布仍穿透、点下去画不出来。
        canvas::set_click_through(false);

        // 展开即默认选中「荧光笔」：展开工具条就是为了标注，
        // 荧光笔是最高频的讲解工具（划重点），省掉每次再点一下的步骤。
        let canvas_hwnd = HWND(TOOLBAR_CANVAS as *mut _);
        if !canvas_hwnd.is_invalid() {
            let state_ptr = TOOLBAR_STATE_PTR as *const RefCell<AppState>;
            if !state_ptr.is_null() {
                canvas::finalize_pending();
                let cur = {
                    let mut st = (*state_ptr).borrow_mut();
                    st.tool = Tool::Highlighter;
                    st.tool
                };
                canvas::show_canvas(canvas_hwnd);
                raise_above_canvas(hwnd);
                crate::cursor::apply(cur);
            }
        }
    } else {
        let s = collapsed_size();
        // 图标左下角对齐面板左下角（与展开互为逆操作）：从展开收回去，
        // 图标正好落在原来面板的底边，不会凭空上浮一段。
        SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            wr.left,
            wr.bottom - s,
            s,
            s,
            SWP_SHOWWINDOW,
        );
        FADE_CUR = 180;
        WIN_W = s;
        WIN_H = s;

        // 收起前把半截折线落定，别让用户白画
        canvas::finalize_pending();
        // 收纳会把 tool 切到 None（相当于离开水印工具）：水印框按「取消」关掉，
        // 不能让预填的文字被当成确认过的水印铺满全屏。普通文字框照旧提交。
        crate::textedit::cancel_watermark_open();
        // 正在打字就先提交（输入框是普通窗口，关掉它键盘焦点才真的还回去）
        crate::textedit::commit_open();
        // 收起工具条也要扫一遍空文字图元：点工具条按钮不会让输入框失焦，
        // 收起这条路径同样可能把「还没写字的空文字框」留在画面上。
        canvas::drop_empty_text();

        // 收纳 = 不再「正在画某个图形」。
        // 画面留着（用户要能看到自己画的东西），工具切到 None：
        // 画布里 None 与 Select 走同一套点选/拖动逻辑，功能不变；
        // 但全局滚轮钩子用 tool != None 判断「工具是否激活」，若留 Select，
        // 收纳后每滚一格都会偷偷调线宽并整屏重绘，还会触发系统提示音。
        // 注意：整体退出标注时画布已经被隐藏了，那种情况不要动状态。
        let canvas = HWND(TOOLBAR_CANVAS as *mut _);
        if !canvas.is_invalid() && IsWindowVisible(canvas).as_bool() {
            let state_ptr = TOOLBAR_STATE_PTR as *const RefCell<AppState>;
            if !state_ptr.is_null() {
                let changed = {
                    let mut st = (*state_ptr).borrow_mut();
                    if st.tool != Tool::None {
                        st.tool = Tool::None;
                        true
                    } else {
                        false
                    }
                };
                if changed {
                    canvas::repaint_global();
                }
            }
        }
        // 收纳后不该再是橡皮擦，换回普通箭头（Select 与 None 都是箭头）
        crate::cursor::apply(Tool::None);
        // 收纳完把键盘焦点还给光标底下那个程序（我们不该占着前台）
        canvas::release_focus();

        // 收进主图标 = 画布不再需要重绘，把大块内存还回去
        release_idle_memory();
        // 收纳态从这一刻开始静置计时：一直没人碰就自动隐藏
        idle_touch(hwnd);
    }
    InvalidateRect(hwnd, None, true);
}

/// 把工具条收进主图标（不切换：已经是收纳态就什么都不做）
pub fn collapse_to_icon() {
    unsafe {
        if TOOLBAR_HWND == 0 || !EXPANDED {
            return;
        }
        toggle_expanded(HWND(TOOLBAR_HWND as *mut _));
    }
}

/// 单实例唤醒：第二个实例启动时广播过来，把「已经跑着的那个」亮出来。
/// 收纳态 → 展开工具条（用户双击后立刻有反馈）；
/// 已展开 → 提到 TOPMOST 带最前并重绘（避免它被别的窗口盖住而看不见）。
pub fn reveal() {
    unsafe {
        if TOOLBAR_HWND == 0 {
            return;
        }
        let hwnd = HWND(TOOLBAR_HWND as *mut _);
        if !EXPANDED {
            toggle_expanded(hwnd);
        } else {
            SetWindowPos(
                hwnd,
                HWND_TOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
            InvalidateRect(hwnd, None, true);
        }
    }
}

/// 供全局钩子调用：空格键 → 收纳 / 展开工具条
pub fn toggle_collapse() {
    unsafe {
        if TOOLBAR_HWND == 0 {
            return;
        }
        let hwnd = HWND(TOOLBAR_HWND as *mut _);
        // 只动工具条本身：画布上已经画好的内容不该因为"收一下工具条"就消失
        toggle_expanded(hwnd);
    }
}

/// 鼠标滚轮改线宽（1~40）。之所以放在这里由全局钩子调用，
/// 是因为本程序的窗口都带 WS_EX_NOACTIVATE，拿不到焦点、收不到滚轮消息。
pub fn adjust_width(delta: f32) {
    unsafe {
        let state_ptr = TOOLBAR_STATE_PTR as *const RefCell<AppState>;
        if state_ptr.is_null() {
            return;
        }
        // 线宽会带着序号 / 水印的字号一起变，只有它们存在时才算一步可撤销的改动
        canvas::mark_style();
        {
            let mut st = (*state_ptr).borrow_mut();
            st.width = (st.width + delta).clamp(1.0, 40.0);
        }
        canvas::sync_watermark();
        canvas::sync_text();
        canvas::sync_number();
        canvas::repaint_global();
        if TOOLBAR_HWND != 0 {
            InvalidateRect(HWND(TOOLBAR_HWND as *mut _), None, true);
        }
    }
}

pub fn is_expanded() -> bool {
    // 亮相期间窗口虽然铺开了，但对用户来说还没「进入标注」，
    // 所以滚轮等外部判断要当成收纳态，别去拦用户的滚轮。
    unsafe { EXPANDED && !PEEK }
}

/// 外部改了 state.tool 后调用：刷新按钮高亮。
/// 文字输入框右键提交会把工具切回「选择」，此时工具条自己收不到任何消息，
/// 不主动重绘的话「文字」按钮还会一直亮着。
pub fn refresh() {
    unsafe {
        if TOOLBAR_HWND != 0 {
            InvalidateRect(HWND(TOOLBAR_HWND as *mut _), None, true);
        }
    }
}
