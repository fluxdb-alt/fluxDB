//! 测试用的假 MySQL 服务端，不连接真实数据库。
//!
//! 用 `TcpListener` 在本地临时端口模拟 MySQL 经典协议的握手、认证、查询和 ping 应答，
//! 记录连接器实际发出的 SQL，并按需返回错误。OceanBase 兼容模式测试通过它检查
//! 会话设置顺序和失败中断，不需要启动真实数据库。

use std::{
    io::{self, Read, Write},
    net::{TcpListener, TcpStream},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

/// 模拟服务端声明的最小能力集：经典协议 4.1、安全认证与认证插件。
///
/// 不声明 SSL（SQLx 的 Preferred 模式自动降级明文）和 DEPRECATE_EOF 等扩展，
/// 使握手与响应保持最小、可预测。
const CAP_PROTOCOL_41: u32 = 1 << 9;
const CAP_SECURE_CONNECTION: u32 = 1 << 15;
const CAP_PLUGIN_AUTH: u32 = 1 << 19;
const SERVER_CAPABILITIES: u32 = CAP_PROTOCOL_41 | CAP_SECURE_CONNECTION | CAP_PLUGIN_AUTH;
const SERVER_IO_TIMEOUT: Duration = Duration::from_secs(5);
const MOCK_NONCE: &[u8; 20] = b"fluxdb-mock-nonce-01";

struct MockState {
    queries: Mutex<Vec<String>>,
    fail_queries: Vec<&'static str>,
    pings: AtomicUsize,
    protocol_errors: Mutex<Vec<String>>,
}

impl MockState {
    fn new(fail_queries: &[&'static str]) -> Self {
        Self {
            queries: Mutex::new(Vec::new()),
            fail_queries: fail_queries.to_vec(),
            pings: AtomicUsize::new(0),
            protocol_errors: Mutex::new(Vec::new()),
        }
    }

    fn record_protocol_error(&self, message: impl Into<String>) {
        self.protocol_errors
            .lock()
            .expect("mock protocol error mutex poisoned")
            .push(message.into());
    }

    pub fn queries(&self) -> Vec<String> {
        self.queries
            .lock()
            .expect("mock query mutex poisoned")
            .clone()
    }

    pub fn take_queries(&self) -> Vec<String> {
        std::mem::take(&mut *self.queries.lock().expect("mock query mutex poisoned"))
    }

    pub fn ping_count(&self) -> usize {
        self.pings.load(Ordering::SeqCst)
    }

    pub fn assert_no_protocol_errors(&self) {
        let errors = self
            .protocol_errors
            .lock()
            .expect("mock protocol error mutex poisoned");
        assert!(
            errors.is_empty(),
            "mock MySQL server recorded protocol errors: {errors:?}"
        );
    }
}

pub struct MockMySqlServer {
    port: u16,
    state: Arc<MockState>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl MockMySqlServer {
    /// 绑定 127.0.0.1 的临时端口并启动串行 accept 线程。
    ///
    /// `fail_queries` 是对 SQL 文本的匹配片段（COM_QUERY 与 COM_STMT_PREPARE 都检查）：
    /// 命中的语句仍会记录，然后返回 ERR(1064)。
    pub fn start(fail_queries: &[&'static str]) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind mock MySQL listener");
        let port = listener
            .local_addr()
            .expect("read mock MySQL listener address")
            .port();
        let state = Arc::new(MockState::new(fail_queries));
        let stop = Arc::new(AtomicBool::new(false));
        let thread_state = Arc::clone(&state);
        let thread_stop = Arc::clone(&stop);
        let thread = thread::spawn(move || {
            loop {
                let (stream, _) = match listener.accept() {
                    Ok(accepted) => accepted,
                    Err(error) => {
                        if !thread_stop.load(Ordering::SeqCst) {
                            thread_state.record_protocol_error(format!("accept failed: {error}"));
                        }
                        break;
                    }
                };
                if thread_stop.load(Ordering::SeqCst) {
                    break;
                }
                if let Err(error) = handle_connection(stream, &thread_state) {
                    thread_state.record_protocol_error(format!("connection failed: {error}"));
                }
            }
        });
        Self {
            port,
            state,
            stop,
            thread: Some(thread),
        }
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn queries(&self) -> Vec<String> {
        self.state.queries()
    }

    pub fn take_queries(&self) -> Vec<String> {
        self.state.take_queries()
    }

    pub fn ping_count(&self) -> usize {
        self.state.ping_count()
    }

    pub fn assert_no_protocol_errors(&self) {
        self.state.assert_no_protocol_errors();
    }
}

impl Drop for MockMySqlServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // 唤醒阻塞在 accept 的服务端线程；之后线程检查 stop 并退出。
        let _ = TcpStream::connect(("127.0.0.1", self.port));
        if let Some(thread) = self.thread.take()
            && thread.join().is_err()
            && !std::thread::panicking()
        {
            panic!("mock MySQL server thread panicked");
        }
    }
}

/// 串行处理一条 TCP 连接：先发握手包；探测连接读完 5 字节即关，真实连接继续认证。
fn handle_connection(mut stream: TcpStream, state: &MockState) -> io::Result<()> {
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(SERVER_IO_TIMEOUT))?;
    stream.set_write_timeout(Some(SERVER_IO_TIMEOUT))?;
    write_packet(&mut stream, 0, &greeting_payload())?;

    // 探测连接只读握手头就关闭；真实连接的下一包是 seq=1 的 HandshakeResponse。
    let Some((sequence, response)) = read_packet(&mut stream)? else {
        return Ok(());
    };
    if response.is_empty() || sequence != 1 {
        state.record_protocol_error(format!(
            "expected HandshakeResponse at sequence 1, got sequence {sequence} and {} bytes",
            response.len()
        ));
        return Ok(());
    }
    // 不校验口令：SQLx 已按 mysql_native_password 完成 scramble，这里直接回认证 OK。
    write_ok(&mut stream, sequence.wrapping_add(1))?;

    let mut next_statement_id: u32 = 1;
    loop {
        let Some((sequence, payload)) = read_packet(&mut stream)? else {
            // 会话设置失败后客户端会直接断开，不会发送 COM_QUIT。
            return Ok(());
        };
        let response_sequence = sequence.wrapping_add(1);
        match payload.first().copied() {
            Some(0x01) => return Ok(()), // COM_QUIT
            Some(0x0e) => {
                // COM_PING
                state.pings.fetch_add(1, Ordering::SeqCst);
                write_ok(&mut stream, response_sequence)?;
            }
            Some(0x03) => {
                // COM_QUERY：先记账，再按注入规则回 OK 或 ERR(1064)。
                let sql = String::from_utf8_lossy(&payload[1..]).into_owned();
                let should_fail = state.fail_queries.iter().any(|needle| sql.contains(needle));
                state
                    .queries
                    .lock()
                    .expect("mock query mutex poisoned")
                    .push(sql);
                if should_fail {
                    write_query_error(&mut stream, response_sequence)?;
                } else {
                    write_ok(&mut stream, response_sequence)?;
                }
            }
            Some(0x16) => {
                // COM_STMT_PREPARE：SQLx 的 `query(...)` 用它执行无绑定参数的初始化 SQL。
                let sql = String::from_utf8_lossy(&payload[1..]).into_owned();
                let should_fail = state.fail_queries.iter().any(|needle| sql.contains(needle));
                state
                    .queries
                    .lock()
                    .expect("mock query mutex poisoned")
                    .push(sql);
                if should_fail {
                    write_query_error(&mut stream, response_sequence)?;
                } else {
                    write_prepare_ok(&mut stream, response_sequence, next_statement_id)?;
                    next_statement_id = next_statement_id.wrapping_add(1);
                }
            }
            Some(0x17) => {
                // COM_STMT_EXECUTE：无绑定参数的初始化语句没有结果集。
                write_ok(&mut stream, response_sequence)?;
            }
            Some(0x19) => {} // COM_STMT_CLOSE：服务端不回包
            Some(command) => {
                state.record_protocol_error(format!("unexpected COM command 0x{command:02x}"));
                write_query_error(&mut stream, response_sequence)?;
                return Ok(());
            }
            None => {
                state.record_protocol_error("empty command packet");
                return Ok(());
            }
        }
    }
}

fn greeting_payload() -> Vec<u8> {
    let mut payload = Vec::new();
    payload.push(0x0a); // protocol_version = 10
    payload.extend_from_slice(b"8.0.36-fluxdb-mock\0");
    payload.extend_from_slice(&1u32.to_le_bytes()); // connection_id
    payload.extend_from_slice(&MOCK_NONCE[..8]); // auth_plugin_data part 1
    payload.push(0); // filler
    let capabilities = SERVER_CAPABILITIES.to_le_bytes();
    payload.extend_from_slice(&capabilities[..2]); // capability flags (lower)
    payload.push(255); // server default collation; SQLx 忽略此值
    payload.extend_from_slice(&2u16.to_le_bytes()); // SERVER_STATUS_AUTOCOMMIT
    payload.extend_from_slice(&capabilities[2..]); // capability flags (upper)
    payload.push(21); // auth_plugin_data_len: 8 + 12 + NUL
    payload.extend_from_slice(&[0u8; 6]); // reserved
    payload.extend_from_slice(&0u32.to_le_bytes()); // 无 MariaDB 扩展能力
    payload.extend_from_slice(&MOCK_NONCE[8..]); // auth_plugin_data part 2
    payload.push(0); // auth_plugin_data 终止 NUL
    payload.extend_from_slice(b"mysql_native_password\0");
    payload
}

/// 读取一个 MySQL 协议包；对端正常关闭或超时返回 `None`（探测连接与失败断开都会这样）。
fn read_packet(stream: &mut TcpStream) -> io::Result<Option<(u8, Vec<u8>)>> {
    let mut header = [0u8; 4];
    match stream.read_exact(&mut header) {
        Ok(()) => {}
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::UnexpectedEof
                    | io::ErrorKind::ConnectionReset
                    | io::ErrorKind::ConnectionAborted
                    | io::ErrorKind::BrokenPipe
                    | io::ErrorKind::WouldBlock
                    | io::ErrorKind::TimedOut
            ) =>
        {
            return Ok(None);
        }
        Err(error) => return Err(error),
    }
    let length = u32::from_le_bytes([header[0], header[1], header[2], 0]);
    let mut payload = vec![0u8; usize::try_from(length).expect("MySQL packet length fits usize")];
    stream.read_exact(&mut payload)?;
    Ok(Some((header[3], payload)))
}

fn write_packet(stream: &mut TcpStream, sequence: u8, payload: &[u8]) -> io::Result<()> {
    let length = u32::try_from(payload.len())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "MySQL packet too large"))?;
    let length = length.to_le_bytes();
    let header = [length[0], length[1], length[2], sequence];
    stream.write_all(&header)?;
    stream.write_all(payload)?;
    stream.flush()
}

/// COM_STMT_PREPARE 响应：无参数，无结果列。
fn write_prepare_ok(stream: &mut TcpStream, sequence: u8, statement_id: u32) -> io::Result<()> {
    let mut payload = Vec::with_capacity(12);
    payload.push(0x00);
    payload.extend_from_slice(&statement_id.to_le_bytes());
    payload.extend_from_slice(&0u16.to_le_bytes()); // columns
    payload.extend_from_slice(&0u16.to_le_bytes()); // params
    payload.push(0x00); // reserved
    payload.extend_from_slice(&0u16.to_le_bytes()); // warnings
    write_packet(stream, sequence, &payload)
}

/// 认证/查询成功的 OK 包：affected_rows=0, last_insert_id=0, AUTOCOMMIT, warnings=0。
fn write_ok(stream: &mut TcpStream, sequence: u8) -> io::Result<()> {
    write_packet(
        stream,
        sequence,
        &[0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00],
    )
}

/// 模拟服务端拒绝查询：ERR 1064 / SQLSTATE 42000，不是 1045（避免被映射成鉴权错误）。
fn write_query_error(stream: &mut TcpStream, sequence: u8) -> io::Result<()> {
    let mut payload = vec![0xff];
    payload.extend_from_slice(&1064u16.to_le_bytes());
    payload.push(b'#');
    payload.extend_from_slice(b"42000");
    payload.extend_from_slice(b"mock MySQL: session setup rejected");
    write_packet(stream, sequence, &payload)
}
