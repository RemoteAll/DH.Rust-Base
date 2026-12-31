//! net::ws_sync —— **同步（仅标准库）WebSocket 客户端**：RFC 6455 握手 + 帧收发。
//!
//! 与 [`super::ws`] 的分工：
//! - `net::ws`（`net` 特性，tokio + fastwebsockets）：**常驻会话**客户端 —— 无限重连、
//!   应用层心跳、访问表、单写通道，适合 Agent 长连接；
//! - 本模块（无特性开关，零额外依赖）：**一问一答的同步客户端**，给「同步阻塞」调用方用
//!   （数据库驱动、CLI、脚本），不必为一个 WS 需求拉 tokio。
//!
//! 能力：自定义升级请求头（`surreal-ns` / `Authorization` 等）、`Sec-WebSocket-Protocol` 协商、
//! `Sec-WebSocket-Accept` 校验、文本/二进制帧、续帧拼接、ping→自动回 pong、pong 忽略、
//! 关帧报错、客户端帧掩码（RFC 要求）。
//! 限制：**只支持明文 `ws://`**（`wss://` 需要 TLS 流，请用 `net::tls` 起流后自行扩展）。
//!
//! 下沉来源（2026-12-31）：Pek.RCode 的 SurrealDB 原生驱动先在手写了一份 WS 客户端，
//! 实测 WebSocket + 连接级鉴权比 HTTP + 每请求 Basic 快 **15.8×**、比 HTTP+JWT+keep-alive
//! 快 ~25%，故把通用部分下沉到这里，RCode 只留 SurrealDB RPC 薄壳。

use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::Duration;

/// WebSocket 客户端错误。
#[derive(Debug)]
pub enum WsError {
    /// 建连失败（TCP 连不上 / DNS / 超时）
    Connect(String),
    /// 握手被拒（状态非 101、`Sec-WebSocket-Accept` 校验不过、响应头异常）
    Handshake(String),
    /// 读写失败（含对端关闭、超时）
    Io(String),
    /// 帧层协议错误（未知 opcode、非 UTF-8 文本帧等）
    Protocol(String),
    /// 对端发来关帧
    Closed(String),
}

impl std::fmt::Display for WsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            WsError::Connect(m) => write!(f, "连接失败：{m}"),
            WsError::Handshake(m) => write!(f, "握手失败：{m}"),
            WsError::Io(m) => write!(f, "读写失败：{m}"),
            WsError::Protocol(m) => write!(f, "协议错误：{m}"),
            WsError::Closed(m) => write!(f, "对端关闭连接：{m}"),
        }
    }
}

impl std::error::Error for WsError {}

/// 一条收到的消息载荷。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WsPayload {
    /// 文本帧（UTF-8）
    Text(String),
    /// 二进制帧
    Binary(Vec<u8>),
}

/// 握手 `Sec-WebSocket-Accept` 计算用的固定 GUID（RFC 6455 §1.3）。
const WS_GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";

/// 同步 WebSocket 连接（一问一答；不自动重连，由调用方决定重连策略）。
pub struct WsConn {
    stream: TcpStream,
    /// 已从 socket 读出、还没被消费的字节（一帧可能跨多次 read）
    buffer: Vec<u8>,
}

impl WsConn {
    /// 建连并完成 HTTP/1.1 升级握手。
    ///
    /// - `path`：请求路径（如 `/rpc`）；
    /// - `subprotocols`：`Sec-WebSocket-Protocol` 候选（空 = 不发该头）；
    /// - `headers`：附加请求头（鉴权、命名空间等）。
    pub fn connect(
        host: &str,
        port: u16,
        path: &str,
        subprotocols: &[&str],
        headers: &[(&str, &str)],
        timeout: Duration,
    ) -> Result<Self, WsError> {
        let addr = format!("{host}:{port}");
        let stream = TcpStream::connect(&addr).map_err(|e| WsError::Connect(format!("{addr}：{e}")))?;
        Self::connect_stream(stream, host, port, path, subprotocols, headers, timeout)
    }

    /// 在既有 TCP 流上握手（便于将来把 TLS 流接进来）。
    #[allow(clippy::too_many_arguments)]
    pub fn connect_stream(
        stream: TcpStream,
        host: &str,
        port: u16,
        path: &str,
        subprotocols: &[&str],
        headers: &[(&str, &str)],
        timeout: Duration,
    ) -> Result<Self, WsError> {
        let _ = stream.set_nodelay(true);
        let _ = stream.set_read_timeout(Some(timeout));
        let _ = stream.set_write_timeout(Some(timeout));
        let mut conn = Self {
            stream,
            buffer: Vec::new(),
        };
        conn.handshake(host, port, path, subprotocols, headers)?;
        Ok(conn)
    }

    /// 发 Upgrade 请求，校验 `101` 与 `Sec-WebSocket-Accept`。
    fn handshake(
        &mut self,
        host: &str,
        port: u16,
        path: &str,
        subprotocols: &[&str],
        headers: &[(&str, &str)],
    ) -> Result<(), WsError> {
        let key = ws_key();
        let mut request = String::new();
        request.push_str(&format!("GET {path} HTTP/1.1\r\n"));
        request.push_str(&format!("Host: {host}:{port}\r\n"));
        request.push_str("Upgrade: websocket\r\nConnection: Upgrade\r\n");
        request.push_str(&format!("Sec-WebSocket-Key: {key}\r\n"));
        request.push_str("Sec-WebSocket-Version: 13\r\n");
        if !subprotocols.is_empty() {
            request.push_str(&format!(
                "Sec-WebSocket-Protocol: {}\r\n",
                subprotocols.join(", ")
            ));
        }
        for (name, value) in headers {
            request.push_str(&format!("{name}: {value}\r\n"));
        }
        request.push_str("\r\n");
        self.stream
            .write_all(request.as_bytes())
            .map_err(|e| WsError::Io(format!("发送握手请求：{e}")))?;

        let head_end = loop {
            if let Some(pos) = find_head_end(&self.buffer) {
                break pos;
            }
            if self.buffer.len() > 16 * 1024 {
                return Err(WsError::Handshake("响应头超过 16 KiB".into()));
            }
            self.fill()?;
        };
        let head = String::from_utf8_lossy(&self.buffer[..head_end]).into_owned();
        // 头部之后的字节属于帧数据，留给后续读取
        self.buffer = self.buffer.split_off(head_end + 4);

        let first_line = head.lines().next().unwrap_or_default();
        if !first_line.contains(" 101 ") {
            return Err(WsError::Handshake(format!(
                "升级被拒：{}",
                snippet(&head.replace("\r\n", " | "))
            )));
        }
        // 校验 Sec-WebSocket-Accept = base64(sha1(key + GUID))
        let expected = ws_accept(&key);
        let accept = head.lines().find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.trim()
                .eq_ignore_ascii_case("sec-websocket-accept")
                .then(|| value.trim().to_string())
        });
        match accept {
            Some(value) if value == expected => Ok(()),
            Some(value) => Err(WsError::Handshake(format!(
                "Sec-WebSocket-Accept 不匹配：期望 {expected}，实际 {value}"
            ))),
            None => Err(WsError::Handshake(
                "响应缺少 Sec-WebSocket-Accept".into(),
            )),
        }
    }

    /// 发一条文本消息（JSON 等）。
    pub fn send_text(&mut self, text: &str) -> Result<(), WsError> {
        self.send_frame(0x1, text.as_bytes())
    }

    /// 发一条二进制消息。
    pub fn send_binary(&mut self, data: &[u8]) -> Result<(), WsError> {
        self.send_frame(0x2, data)
    }

    /// 收一条消息（自动处理 ping→pong、续帧拼接；关帧返回 [`WsError::Closed`]）。
    pub fn recv_message(&mut self) -> Result<WsPayload, WsError> {
        let mut payload: Vec<u8> = Vec::new();
        let mut binary = false;
        loop {
            let head = self.read_exact(2)?;
            let fin = head[0] & 0x80 != 0;
            let opcode = head[0] & 0x0F;
            let masked = head[1] & 0x80 != 0;
            let mut len = (head[1] & 0x7F) as usize;
            if len == 126 {
                let bytes = self.read_exact(2)?;
                len = u16::from_be_bytes([bytes[0], bytes[1]]) as usize;
            } else if len == 127 {
                let bytes = self.read_exact(8)?;
                let mut arr = [0u8; 8];
                arr.copy_from_slice(&bytes);
                len = u64::from_be_bytes(arr) as usize;
            }
            let mask = if masked {
                let bytes = self.read_exact(4)?;
                Some([bytes[0], bytes[1], bytes[2], bytes[3]])
            } else {
                None
            };
            let mut body = self.read_exact(len)?;
            if let Some(mask) = mask {
                for (i, byte) in body.iter_mut().enumerate() {
                    *byte ^= mask[i % 4];
                }
            }
            match opcode {
                // 续帧
                0x0 => {
                    payload.extend_from_slice(&body);
                    if fin {
                        return payload_of(binary, payload);
                    }
                }
                // 文本 / 二进制
                0x1 | 0x2 => {
                    binary = opcode == 0x2;
                    payload = body;
                    if fin {
                        return payload_of(binary, payload);
                    }
                }
                // 关帧
                0x8 => {
                    return Err(WsError::Closed(snippet(&String::from_utf8_lossy(&body))));
                }
                // ping → 自动回 pong（RFC 要求带同一载荷）
                0x9 => self.send_frame(0xA, &body)?,
                // pong：忽略
                0xA => {}
                other => {
                    return Err(WsError::Protocol(format!("未知 WebSocket opcode {other}")));
                }
            }
        }
    }

    /// 收一条**文本**消息（收到二进制帧则报错）。
    pub fn recv_text(&mut self) -> Result<String, WsError> {
        match self.recv_message()? {
            WsPayload::Text(text) => Ok(text),
            WsPayload::Binary(bytes) => Err(WsError::Protocol(format!(
                "期望文本帧，收到二进制帧（{} 字节）",
                bytes.len()
            ))),
        }
    }

    /// 主动关闭（尽力发关帧，忽略失败）。
    pub fn close(&mut self) {
        let _ = self.send_frame(0x8, &[]);
        let _ = self.stream.shutdown(std::net::Shutdown::Both);
    }

    /// 发一帧（客户端帧必须掩码，RFC 6455 §5.1）。
    fn send_frame(&mut self, opcode: u8, payload: &[u8]) -> Result<(), WsError> {
        let len = payload.len();
        let mut frame = Vec::with_capacity(len + 14);
        frame.push(0x80 | opcode);
        if len < 126 {
            frame.push(0x80 | len as u8);
        } else if len <= u16::MAX as usize {
            frame.push(0x80 | 126);
            frame.extend_from_slice(&(len as u16).to_be_bytes());
        } else {
            frame.push(0x80 | 127);
            frame.extend_from_slice(&(len as u64).to_be_bytes());
        }
        let mask = mask_key();
        frame.extend_from_slice(&mask);
        frame.extend(payload.iter().enumerate().map(|(i, b)| b ^ mask[i % 4]));
        self.stream
            .write_all(&frame)
            .map_err(|e| WsError::Io(format!("发送帧：{e}")))
    }

    /// 从缓冲区取 `n` 字节（不足继续读 socket）。
    fn read_exact(&mut self, n: usize) -> Result<Vec<u8>, WsError> {
        while self.buffer.len() < n {
            self.fill()?;
        }
        let rest = self.buffer.split_off(n);
        let out = std::mem::replace(&mut self.buffer, rest);
        Ok(out)
    }

    /// 从 socket 再读一些字节进缓冲区。
    fn fill(&mut self) -> Result<(), WsError> {
        let mut chunk = [0u8; 16 * 1024];
        match self.stream.read(&mut chunk) {
            Ok(0) => Err(WsError::Io("对端已关闭 TCP 连接".into())),
            Ok(n) => {
                self.buffer.extend_from_slice(&chunk[..n]);
                Ok(())
            }
            Err(e) => Err(WsError::Io(format!("{e}"))),
        }
    }
}

/// 载荷按帧类型装箱。
fn payload_of(binary: bool, payload: Vec<u8>) -> Result<WsPayload, WsError> {
    if binary {
        return Ok(WsPayload::Binary(payload));
    }
    String::from_utf8(payload)
        .map(WsPayload::Text)
        .map_err(|e| WsError::Protocol(format!("文本帧不是合法 UTF-8：{e}")))
}

/// 头部结束位置（`\r\n\r\n` 的起始下标）。
fn find_head_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

/// 截断文本用于错误提示。
fn snippet(text: &str) -> String {
    text.chars().take(200).collect()
}

/// 生成 `Sec-WebSocket-Key`（16 字节 OS 随机 → base64）。
fn ws_key() -> String {
    crate::sign::base64_encode(&crate::random::bytes(16))
}

/// 计算期望的 `Sec-WebSocket-Accept`：`base64(sha1(key + GUID))`。
pub fn ws_accept(key: &str) -> String {
    let digest = crate::sign::sha1_hex(&format!("{key}{WS_GUID}"));
    let bytes = crate::sign::hex_decode(&digest).unwrap_or_default();
    crate::sign::base64_encode(&bytes)
}

/// 4 字节掩码（客户端帧必带）。
fn mask_key() -> [u8; 4] {
    let bytes = crate::random::bytes(4);
    [bytes[0], bytes[1], bytes[2], bytes[3]]
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::thread;

    #[test]
    fn ws_accept_matches_rfc6455_example() {
        // RFC 6455 §1.3 的官方示例
        assert_eq!(
            ws_accept("dGhlIHNhbXBsZSBub25jZQ=="),
            "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
        );
    }

    #[test]
    fn ws_key_is_16_bytes_base64() {
        let key = ws_key();
        assert_eq!(key.len(), 24, "key={key}");
        assert!(key.ends_with("=="), "key={key}");
        assert_ne!(ws_key(), key, "每次应不同");
    }

    #[test]
    fn find_head_end_locates_crlfcrlf() {
        let buf = b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\n\r\nBODY";
        let pos = find_head_end(buf).unwrap();
        assert_eq!(&buf[pos..pos + 4], b"\r\n\r\n");
        assert!(find_head_end(b"HTTP/1.1 101\r\n").is_none());
    }

    /// 对一个本地 mock 服务端跑通：握手（Accept 校验）→ 文本往返 → ping/pong → 关帧。
    #[test]
    fn handshake_and_text_roundtrip_over_loopback() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            // 读请求头
            let mut buf = Vec::new();
            let mut chunk = [0u8; 1024];
            loop {
                let n = sock.read(&mut chunk).unwrap();
                buf.extend_from_slice(&chunk[..n]);
                if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
            let head = String::from_utf8_lossy(&buf).into_owned();
            let key = head
                .lines()
                .find_map(|l| l.strip_prefix("Sec-WebSocket-Key: "))
                .unwrap()
                .trim()
                .to_string();
            let accept = ws_accept(&key);
            let response = format!(
                "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
            );
            sock.write_all(response.as_bytes()).unwrap();

            // 读一条客户端文本帧（必须掩码）
            let mut head2 = [0u8; 2];
            sock.read_exact(&mut head2).unwrap();
            assert_eq!(head2[0] & 0x0F, 0x1, "应收到文本帧");
            assert_ne!(head2[1] & 0x80, 0, "客户端帧必须掩码");
            let len = (head2[1] & 0x7F) as usize;
            let mut mask = [0u8; 4];
            sock.read_exact(&mut mask).unwrap();
            let mut body = vec![0u8; len];
            sock.read_exact(&mut body).unwrap();
            for (i, b) in body.iter_mut().enumerate() {
                *b ^= mask[i % 4];
            }
            assert_eq!(String::from_utf8(body.clone()).unwrap(), "hello");

            // 先发 ping（不带掩码，服务端帧），再发文本帧 "world"
            sock.write_all(&[0x89, 0x00]).unwrap();
            let payload = b"world";
            let mut frame = vec![0x81, payload.len() as u8];
            frame.extend_from_slice(payload);
            sock.write_all(&frame).unwrap();

            // 期望收到 pong（0xA）与关帧
            let mut h3 = [0u8; 2];
            sock.read_exact(&mut h3).unwrap();
            assert_eq!(h3[0] & 0x0F, 0xA, "应自动回 pong");
            let mut mask2 = [0u8; 4];
            sock.read_exact(&mut mask2).unwrap();
            let mut rest = vec![0u8; (h3[1] & 0x7F) as usize];
            sock.read_exact(&mut rest).unwrap();
        });

        let mut conn = WsConn::connect(
            "127.0.0.1",
            port,
            "/rpc",
            &["json"],
            &[("X-Test", "1"), ("surreal-ns", "test")],
            Duration::from_secs(5),
        )
        .unwrap();
        conn.send_text("hello").unwrap();
        assert_eq!(conn.recv_text().unwrap(), "world");
        conn.close();
        server.join().unwrap();
    }

    /// 握手被拒（非 101）要报 `Handshake`。
    #[test]
    fn handshake_rejection_is_reported() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            let mut chunk = [0u8; 1024];
            let _ = sock.read(&mut chunk).unwrap();
            let _ = sock.write_all(b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\n\r\n");
        });
        let err = WsConn::connect(
            "127.0.0.1",
            port,
            "/rpc",
            &[],
            &[],
            Duration::from_secs(5),
        )
        .err()
        .expect("应失败");
        match err {
            WsError::Handshake(msg) => assert!(msg.contains("升级被拒"), "{msg}"),
            other => panic!("期望 Handshake，得到 {other:?}"),
        }
    }
}
