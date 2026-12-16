//! 单实例守卫 + 首实例激活通道。
//!
//! 早期实现用固定端口 `127.0.0.1:49271` 同时当锁和激活通道。这个端口落在系统
//! 动态端口范围（49152-65535）内：Windows 的 winnat / Hyper-V 每次开机会把其中
//! 若干段划为保留端口，落进去时 `bind` 返回 WSAEACCES(10013)、`connect` 超时，
//! 旧逻辑把它判成「既有实例不响应」并退出，表现为打不开（端口段每次开机随机，
//! 所以时好时坏）。macOS 的临时端口范围也覆盖它，别的程序的连接同样能占住它。
//!
//! 现在锁和通道分开，不再依赖任何固定端口：
//! - 锁是数据目录下 [`INSTANCE_LOCK_FILE`] 上的独占文件锁，由首实例持有到进程
//!   退出；进程崩溃时内核自动释放，不会留下僵死的锁。
//! - 激活通道是首实例绑定的 `127.0.0.1:0`，端口由系统分配，因而不会落进保留段；
//!   实际地址写进 [`ENDPOINT_FILE`]。
//! - 「抢锁」与「读/写端点」都在 [`ENDPOINT_FILE`] 的独占锁内完成，所以只要实例锁
//!   被持有，端点文件就一定指向持有者，第二实例读到的不会是上一次运行留下的旧地址。
//! - 交接门只在启动瞬间被持有，等它有总时限 [`GATE_TIMEOUT`]：持有者若停在门内
//!   （被挂起、调试暂停），第二实例按「既有实例不响应」报错，不会无限卡在启动前。
//! - 第二实例拿到首实例回执后才退出；有实例却唤不醒时弹出可见错误，而不是静默消失。
//!
//! Refs #4155.

use std::fs::{File, OpenOptions, TryLockError};
use std::io::{Read, Seek, SeekFrom, Write};
use std::net::{Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::path::Path;
use std::time::{Duration, Instant};

/// 首实例存活期间持有其独占锁的文件。
const INSTANCE_LOCK_FILE: &str = "gui.instance.lock";
/// 首实例激活通道地址；其独占锁是抢锁与读写端点的交接门。
const ENDPOINT_FILE: &str = "gui.instance.endpoint";

const ACTIVATE_REQUEST: &[u8] = b"AM-ACTIVATE-V1\n";
const ACTIVATE_ACK: &[u8] = b"AM-OK-V1\n";
const ACTIVATE_FAIL: &[u8] = b"AM-FAIL-V1\n";

/// 等待交接门的总时限。正常持有只有几微秒，超时说明持有者停在了门内。
const GATE_TIMEOUT: Duration = Duration::from_secs(2);
/// 交接门被占用时两次尝试之间的间隔。
const GATE_RETRY_INTERVAL: Duration = Duration::from_millis(10);

/// 第二实例连接既有实例的最长等待。
const CONNECT_TIMEOUT: Duration = Duration::from_millis(400);
/// 首实例唤起主窗口的最长等待：跨线程投递 + 可能的窗口重建。
const ACTIVATE_TIMEOUT: Duration = Duration::from_secs(15);
/// 单次请求/回执读写超时。
const IO_TIMEOUT: Duration = Duration::from_millis(1500);

/// 抢锁结果。
pub enum Acquired {
    /// 本进程是首个实例；需交给 [`spawn_activation_listener`] 常驻接受激活请求。
    Primary(Primary),
    /// 已有实例在线，且主窗口已被成功带到前台。
    Activated,
    /// 数据目录或锁文件不可用。照常启动，只放弃这一轮的单实例保护：能打开比保护更优先。
    PrimaryWithoutLock(String),
    /// 已有实例持有锁，但没能唤醒它的主窗口（僵死或卡住）。
    Unresponsive(String),
}

/// 首实例：持有实例锁，并在系统分配的回环端口上接受激活请求。
pub struct Primary {
    /// 只为持有而存在：锁随文件句柄关闭释放，进程退出或崩溃时由内核关闭。
    _instance_lock: File,
    listener: TcpListener,
}

impl Primary {
    /// 按值消费：实例锁与监听者一同活到激活线程结束，也就是进程结束。
    fn serve(self, app: &tauri::AppHandle) {
        for incoming in self.listener.incoming() {
            let Ok(stream) = incoming else { continue };
            serve_activation(stream, app);
        }
    }
}

/// 抢锁；未抢到时会尝试唤醒既有实例。
pub fn acquire() -> Acquired {
    match am_core::storage::default_base_dir() {
        Ok(dir) => acquire_in(&dir, GATE_TIMEOUT),
        Err(e) => Acquired::PrimaryWithoutLock(format!("无法确定数据目录: {e:#}")),
    }
}

fn acquire_in(dir: &Path, gate_timeout: Duration) -> Acquired {
    match claim(dir, gate_timeout) {
        Ok(Claim::Won(primary)) => Acquired::Primary(primary),
        Ok(Claim::Held(endpoint)) => match endpoint.and_then(activate_existing_at) {
            Ok(()) => Acquired::Activated,
            Err(reason) => Acquired::Unresponsive(reason),
        },
        Ok(Claim::GateStalled) => Acquired::Unresponsive(format!(
            "另一个实例正在启动但 {gate_timeout:?} 内没有完成交接（{}）",
            dir.join(ENDPOINT_FILE).display()
        )),
        Err(e) => Acquired::PrimaryWithoutLock(format!(
            "单实例锁不可用（{}）: {e}；照常启动，本轮不启用单实例保护",
            dir.display()
        )),
    }
}

enum Claim {
    Won(Primary),
    /// 既有实例的激活地址；端点文件内容不合法时为原因。
    Held(Result<SocketAddr, String>),
    /// 交接门在时限内一直被别的进程持有。
    GateStalled,
}

fn claim(dir: &Path, gate_timeout: Duration) -> std::io::Result<Claim> {
    std::fs::create_dir_all(dir)?;
    let mut gate = open_lock_file(&dir.join(ENDPOINT_FILE))?;
    if !lock_within(&gate, gate_timeout)? {
        return Ok(Claim::GateStalled);
    }

    let instance_lock = open_lock_file(&dir.join(INSTANCE_LOCK_FILE))?;
    match instance_lock.try_lock() {
        Ok(()) => {
            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
            gate.set_len(0)?;
            gate.seek(SeekFrom::Start(0))?;
            write!(gate, "{}", listener.local_addr()?)?;
            Ok(Claim::Won(Primary {
                _instance_lock: instance_lock,
                listener,
            }))
        }
        Err(TryLockError::WouldBlock) => {
            let mut recorded = String::new();
            gate.read_to_string(&mut recorded)?;
            Ok(Claim::Held(recorded.trim().parse().map_err(|e| {
                format!("既有实例的激活地址「{}」不合法: {e}", recorded.trim())
            })))
        }
        Err(TryLockError::Error(e)) => Err(e),
    }
}

/// std 的文件锁只有无限阻塞的 `lock` 和立即返回的 `try_lock`，限时等待只能轮询。
fn lock_within(file: &File, timeout: Duration) -> std::io::Result<bool> {
    let deadline = Instant::now() + timeout;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(true),
            Err(TryLockError::WouldBlock) if Instant::now() < deadline => {
                std::thread::sleep(GATE_RETRY_INTERVAL)
            }
            Err(TryLockError::WouldBlock) => return Ok(false),
            Err(TryLockError::Error(e)) => return Err(e),
        }
    }
}

fn open_lock_file(path: &Path) -> std::io::Result<File> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
}

fn activate_existing_at(addr: SocketAddr) -> Result<(), String> {
    let mut stream = TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT)
        .map_err(|e| format!("无法连接既有实例 {addr}: {e}"))?;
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
pub fn spawn_activation_listener(primary: Primary, app: tauri::AppHandle) {
    let spawned = std::thread::Builder::new()
        .name("am-instance-activate".into())
        .spawn(move || primary.serve(&app));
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

/// Wait for the same serialized restore used by tray clicks.
fn request_activation(app: &tauri::AppHandle) -> bool {
    let (tx, rx) = std::sync::mpsc::channel();
    crate::tray::dispatch(app, move |handle| {
        let _ = tx.send(crate::tray::activate_main_window(handle));
    });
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
        (addr, answer_once(listener, reply))
    }

    fn answer_once(
        listener: TcpListener,
        reply: &'static [u8],
    ) -> std::thread::JoinHandle<Vec<u8>> {
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept activation");
            let mut buf = [0u8; 64];
            let received = stream.read(&mut buf).unwrap_or(0);
            let request = buf[..received].to_vec();
            let _ = stream.write_all(reply);
            let _ = stream.flush();
            request
        })
    }

    fn fresh_dir() -> std::path::PathBuf {
        std::env::temp_dir().join(format!("am-single-instance-{}", uuid::Uuid::new_v4()))
    }

    fn expect_primary(acquired: Acquired) -> Primary {
        match acquired {
            Acquired::Primary(primary) => primary,
            other => panic!("应当成为首实例，实际: {}", describe(&other)),
        }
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

        let reason = activate_existing_at(addr).expect_err("回执为失败时不应视为已唤起");

        assert!(
            reason.contains("回执异常"),
            "错误应说明回执异常，实际: {reason}"
        );
        let _ = primary.join();
    }

    #[test]
    fn peer_that_never_answers_is_not_mistaken_for_a_wakeup() {
        // 对端不认协议直接断开，必须报错而不是假装已唤起。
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

    #[test]
    fn running_instance_is_activated_instead_of_starting_second() {
        let dir = fresh_dir();
        let Primary {
            _instance_lock,
            listener,
        } = expect_primary(acquire_in(&dir, GATE_TIMEOUT));
        let primary = answer_once(listener, ACTIVATE_ACK);

        match acquire_in(&dir, GATE_TIMEOUT) {
            Acquired::Activated => {}
            other => panic!("已有实例应当被唤醒，实际: {}", describe(&other)),
        }
        assert!(primary
            .join()
            .expect("primary thread")
            .starts_with(b"AM-ACTIVATE"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn exited_instance_does_not_block_the_next_launch() {
        // 进程退出（含崩溃）即关闭锁文件句柄；残留的端点文件不能让下一次启动误判。
        let dir = fresh_dir();
        drop(expect_primary(acquire_in(&dir, GATE_TIMEOUT)));

        drop(expect_primary(acquire_in(&dir, GATE_TIMEOUT)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stalled_startup_is_reported_within_the_deadline_and_clears_after_release() {
        // 持有交接门的进程被挂起：第二实例必须在时限内报错，而不是卡在启动前。
        let dir = fresh_dir();
        std::fs::create_dir_all(&dir).expect("create dir");
        let stalled = open_lock_file(&dir.join(ENDPOINT_FILE)).expect("open gate");
        stalled.lock().expect("hold gate");
        let deadline = Duration::from_millis(100);

        let started = Instant::now();
        match acquire_in(&dir, deadline) {
            Acquired::Unresponsive(_) => {}
            other => panic!("交接门被占时应报告不响应，实际: {}", describe(&other)),
        }
        assert!(
            started.elapsed() < deadline * 10,
            "应在时限附近返回，实际用时 {:?}",
            started.elapsed()
        );

        drop(stalled);
        drop(expect_primary(acquire_in(&dir, deadline)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn describe(acquired: &Acquired) -> String {
        match acquired {
            Acquired::Primary(_) => "Primary".to_string(),
            Acquired::Activated => "Activated".to_string(),
            Acquired::PrimaryWithoutLock(reason) => format!("PrimaryWithoutLock({reason})"),
            Acquired::Unresponsive(reason) => format!("Unresponsive({reason})"),
        }
    }
}
