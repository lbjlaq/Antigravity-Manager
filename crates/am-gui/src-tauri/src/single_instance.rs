//! 单实例守卫 + 首实例激活通道。
//!
//! 旧实现只用 `TcpListener::bind("127.0.0.1:49271")` 抢占端口，`Err` 即打印一行
//! stderr 后 `return`。当首个实例已把主窗口隐藏进托盘（并在闲置 180s 后被轻量模式
//! 回收 WebView 进程）而托盘图标又不可见时，用户再次双击快捷方式只会拉起一个立刻
//! 退出、毫无反馈的进程，表现为「程序打不开」，且只能结束进程或重启系统才能恢复。
//! GUI 子系统进程没有控制台，那行 stderr 对用户等同于不存在。
//!
//! 现在同一端口同时承担锁与激活通道：
//! - 首实例在接受连接后把主窗口带到前台（必要时重建被轻量模式销毁的窗口）；
//! - 第二实例拿到回执后才退出，因此「双击图标」与「窗口出现」重新对齐；
//! - 端口被占用但对端毫无响应时输出可见错误，而不是静默消失。
//!
//! Refs #4155.

use std::io::{Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::time::Duration;

/// 单实例锁端口。沿用历史端口号，避免升级瞬间出现短暂双实例。
pub const LOCK_ADDR: &str = "127.0.0.1:49271";

const ACTIVATE_REQUEST: &[u8] = b"AM-ACTIVATE-V1\n";
const ACTIVATE_ACK: &[u8] = b"AM-OK-V1\n";
const ACTIVATE_FAIL: &[u8] = b"AM-FAIL-V1\n";

/// 第二实例连接既有实例的最长等待。
const CONNECT_TIMEOUT: Duration = Duration::from_millis(400);
/// 首实例唤起主窗口的最长等待：跨线程投递 + 可能的窗口重建。
const ACTIVATE_TIMEOUT: Duration = Duration::from_millis(2500);
/// 单次请求/回执读写超时。
const IO_TIMEOUT: Duration = Duration::from_millis(1500);

/// 抢锁结果。
pub enum Acquired {
    /// 本进程是首个实例；listener 需交给 [`spawn_activation_listener`] 常驻接受激活请求。
    Primary(TcpListener),
    /// 已有实例在线，且主窗口已被成功带到前台。
    Activated,
    /// 端口被占用，但对端不响应本应用的激活请求（僵死实例或被其他程序占用）。
    Unresponsive(String),
}

/// 抢占单实例锁；未抢到时会尝试唤醒既有实例。
pub fn acquire() -> Acquired {
    match TcpListener::bind(LOCK_ADDR) {
        Ok(listener) => Acquired::Primary(listener),
        Err(bind_err) => match activate_existing() {
            Ok(()) => Acquired::Activated,
            Err(reason) => Acquired::Unresponsive(format!("{reason}；端口占用错误: {bind_err}")),
        },
    }
}

fn lock_addr() -> Result<SocketAddr, String> {
    LOCK_ADDR
        .parse()
        .map_err(|e| format!("非法的单实例锁地址 {LOCK_ADDR}: {e}"))
}

/// 作为第二实例，请求既有实例把主窗口带到前台。
fn activate_existing() -> Result<(), String> {
    activate_existing_at(lock_addr()?)
}

fn activate_existing_at(addr: SocketAddr) -> Result<(), String> {
    let mut stream = TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT)
        .map_err(|e| format!("无法连接既有实例: {e}"))?;
    let _ = stream.set_write_timeout(Some(IO_TIMEOUT));
    let _ = stream.set_read_timeout(Some(ACTIVATE_TIMEOUT));

    stream
        .write_all(ACTIVATE_REQUEST)
        .map_err(|e| format!("发送激活请求失败: {e}"))?;
    let _ = stream.flush();

    let mut buf = [0u8; 32];
    let received = stream
        .read(&mut buf)
        .map_err(|e| format!("等待既有实例回执失败: {e}"))?;
    if buf[..received].starts_with(ACTIVATE_ACK) {
        Ok(())
    } else {
        Err(format!(
            "既有实例回执异常: {}",
            String::from_utf8_lossy(&buf[..received]).trim()
        ))
    }
}

/// 在首实例中常驻接受激活请求。线程失败不影响应用本体，仅失去「双击图标唤起」能力。
pub fn spawn_activation_listener(listener: TcpListener, app: tauri::AppHandle) {
    let spawned = std::thread::Builder::new()
        .name("am-instance-activate".into())
        .spawn(move || {
            for incoming in listener.incoming() {
                let Ok(stream) = incoming else { continue };
                serve_activation(stream, &app);
            }
        });
    if let Err(e) = spawned {
        eprintln!("[SingleInstance] 激活通道线程启动失败: {e}");
    }
}

fn serve_activation(mut stream: TcpStream, app: &tauri::AppHandle) {
    let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
    let _ = stream.set_write_timeout(Some(IO_TIMEOUT));

    let mut buf = [0u8; 64];
    let Ok(received) = stream.read(&mut buf) else {
        return;
    };
    // 只认本应用的协议前缀：其他程序对端口的探测一律不回应，交由对方超时处理。
    if !buf[..received].starts_with(b"AM-ACTIVATE") {
        return;
    }

    let ack: &[u8] = if request_activation(app) {
        ACTIVATE_ACK
    } else {
        ACTIVATE_FAIL
    };
    let _ = stream.write_all(ack);
    let _ = stream.flush();
    let _ = stream.shutdown(Shutdown::Both);
}

/// 把「显示主窗口」投递到 UI 线程并等待结果，避免在激活线程里直接碰窗口。
fn request_activation(app: &tauri::AppHandle) -> bool {
    let (tx, rx) = std::sync::mpsc::channel();
    let handle = app.clone();
    let posted = app.run_on_main_thread(move || {
        let _ = tx.send(crate::tray::activate_main_window(&handle));
    });
    if posted.is_err() {
        return false;
    }
    rx.recv_timeout(ACTIVATE_TIMEOUT).unwrap_or(false)
}

/// 端口被占用但对端不响应：显式告诉用户发生了什么，而不是静默退出。
pub fn report_unresponsive(reason: &str) {
    let message = format!(
        "Antigravity Manager 似乎已在运行，但无法唤醒它的主窗口。\n\n{reason}\n\n\
         请在任务管理器中结束 am-gui.exe（Antigravity Manager）后重新打开。"
    );
    eprintln!("{message}");
    #[cfg(windows)]
    native_error_box(&message);
}

/// Windows 无控制台，只有原生对话框能让「打不开」变得可见。
#[cfg(windows)]
fn native_error_box(message: &str) {
    const MB_ICONERROR: u32 = 0x0000_0010;
    const MB_TOPMOST: u32 = 0x0004_0000;

    extern "system" {
        fn MessageBoxW(
            hwnd: *mut core::ffi::c_void,
            text: *const u16,
            caption: *const u16,
            u_type: u32,
        ) -> i32;
    }

    use std::os::windows::ffi::OsStrExt;
    fn wide(value: &str) -> Vec<u16> {
        std::ffi::OsStr::new(value)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    let text = wide(message);
    let caption = wide("Antigravity Manager");
    // SAFETY: 两个 UTF-16 缓冲区均以 NUL 结尾且在调用期间保持存活；空句柄表示无父窗口。
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            text.as_ptr(),
            caption.as_ptr(),
            MB_ICONERROR | MB_TOPMOST,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 用随机端口模拟一个在线首实例，返回它收到的请求字节。
    fn spawn_primary(reply: &'static [u8]) -> (SocketAddr, std::thread::JoinHandle<Vec<u8>>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
        let addr = listener.local_addr().expect("local addr");
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept activation");
            let mut buf = [0u8; 64];
            let received = stream.read(&mut buf).unwrap_or(0);
            let request = buf[..received].to_vec();
            let _ = stream.write_all(reply);
            let _ = stream.flush();
            request
        });
        (addr, handle)
    }

    #[test]
    fn activation_request_reaches_primary_and_ack_is_accepted() {
        let (addr, primary) = spawn_primary(ACTIVATE_ACK);

        assert!(activate_existing_at(addr).is_ok());

        let request = primary.join().expect("primary thread");
        assert!(
            request.starts_with(b"AM-ACTIVATE"),
            "应使用激活协议前缀，实际: {:?}",
            String::from_utf8_lossy(&request)
        );
    }

    #[test]
    fn failed_activation_reply_is_reported_instead_of_silently_accepted() {
        let (addr, primary) = spawn_primary(ACTIVATE_FAIL);

        let err = activate_existing_at(addr).expect_err("回执为失败时不应视为已唤起");

        assert!(err.contains("回执异常"), "错误应说明回执异常，实际: {err}");
        let _ = primary.join();
    }

    #[test]
    fn peer_that_never_answers_is_not_mistaken_for_a_wakeup() {
        // 端口被其他程序占用：对端不认协议直接断开，必须报错而不是假装已唤起。
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
        let addr = listener.local_addr().expect("local addr");
        let holder = std::thread::spawn(move || {
            let (stream, _) = listener.accept().expect("accept activation");
            drop(stream);
        });

        assert!(
            activate_existing_at(addr).is_err(),
            "对端不响应时必须报告失败"
        );
        let _ = holder.join();
    }
}
