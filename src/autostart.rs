// 开机自动启动：往 HKCU\Software\Microsoft\Windows\CurrentVersion\Run 写一个值。
//
// 为什么用注册表而不是「启动」文件夹里的快捷方式：
//   · 本程序是免安装的单文件 exe，写一个 Run 值就够了，不落 .lnk 文件；
//   · 关掉时直接删值，系统里一点残留都没有；
//   · HKCU 不需要管理员权限。
//
// 值名固定 ScreenMarker、数据是带引号的当前 exe 全路径 —— 路径里有空格也能正确启动。

use windows::core::PCWSTR;
use windows::Win32::System::Registry::*;

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const VALUE_NAME: &str = "ScreenMarker";

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// 当前 exe 的完整路径（不带引号）
pub fn exe_path() -> String {
    std::env::current_exe()
        .map(|p| p.display().to_string())
        .unwrap_or_default()
}

/// 写进注册表的那条命令：带引号，防止路径里的空格把参数拆开
fn command_line() -> String {
    format!("\"{}\"", exe_path())
}

fn open_key(write: bool) -> Option<HKEY> {
    let key = wide(RUN_KEY);
    let mut hkey = HKEY::default();
    let access = if write {
        KEY_READ | KEY_SET_VALUE
    } else {
        KEY_READ
    };
    let ret = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, PCWSTR(key.as_ptr()), 0, access, &mut hkey) };
    if ret.0 == 0 {
        Some(hkey)
    } else {
        None
    }
}

/// 读出注册表里登记的命令；没登记返回 None
fn stored_command() -> Option<String> {
    let hkey = open_key(false)?;
    let name = wide(VALUE_NAME);
    let mut buf = [0u8; 2048];
    let mut size = buf.len() as u32;
    let ret = unsafe {
        RegQueryValueExW(
            hkey,
            PCWSTR(name.as_ptr()),
            None,
            None,
            Some(buf.as_mut_ptr()),
            Some(&mut size),
        )
    };
    unsafe { RegCloseKey(hkey) };
    if ret.0 != 0 || size < 2 {
        return None;
    }
    // 注册表里存的是 UTF-16LE（含结尾 0）
    let units: Vec<u16> = buf[..size as usize]
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .take_while(|&u| u != 0)
        .collect();
    Some(String::from_utf16_lossy(&units))
}

/// 现在是不是开机自启状态。
/// 只有「登记的就是当前这个 exe」才算开着：换目录重新放一份 exe 之后，
/// 老路径那条记录不该再让开关显示为「开」。
pub fn is_enabled() -> bool {
    match stored_command() {
        Some(cmd) => {
            let norm = |s: &str| s.trim().trim_matches('"').replace('/', "\\").to_lowercase();
            norm(&cmd) == norm(&exe_path())
        }
        None => false,
    }
}

/// 打开 / 关闭开机自启。返回是否操作成功（注册表被安全软件拦下时会失败）。
pub fn set_enabled(on: bool) -> bool {
    let Some(hkey) = open_key(true) else {
        return false;
    };
    let name = wide(VALUE_NAME);
    let ret = unsafe {
        if on {
            let cmd = command_line();
            let data: Vec<u16> = cmd.encode_utf16().chain(std::iter::once(0)).collect();
            let bytes = std::slice::from_raw_parts(
                data.as_ptr() as *const u8,
                data.len() * std::mem::size_of::<u16>(),
            );
            RegSetValueExW(hkey, PCWSTR(name.as_ptr()), 0, REG_SZ, Some(bytes))
        } else {
            RegDeleteValueW(hkey, PCWSTR(name.as_ptr()))
        }
    };
    unsafe { RegCloseKey(hkey) };
    // 删除一个本来就不存在的值也算成功（ERROR_FILE_NOT_FOUND）
    ret.0 == 0 || (!on && ret.0 == 2)
}
