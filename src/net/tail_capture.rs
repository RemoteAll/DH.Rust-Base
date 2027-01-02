//! 流式响应的**尾部**滚动捕获（只保留最后 `limit` 字节；零拷贝裁剪）。
//!
//! 为什么需要它：代理 / 中转类服务边转发边解析时，要解析的东西（OpenAI 语义下的 `usage`）
//! 往往只出现在**流的最后一个 chunk** —— 留头部等于在响应超限时把要解析的部分截掉。
//!
//! 为什么不是 `Vec::drain(..n)`：每次追加都移动整段（上限 256 KB × 每块）会放大成几十倍 memmove；
//! 这里持有 `Bytes` 引用 + `Bytes::slice` 裁剪：追加 O(1)、裁剪零拷贝。
//!
//! 下沉自 Pek.DeepSeekProxy `proxy::TailCapture`（2026-12-29；纯数据结构，无业务耦合）。

use std::collections::VecDeque;

use bytes::Bytes;

/// 尾部滚动捕获：始终保留**最后** `limit` 字节。
///
/// ```
/// use bytes::Bytes;
/// let mut cap = dhrust::net::tail_capture::TailCapture::new(4);
/// cap.push(&Bytes::from_static(b"abc"));
/// cap.push(&Bytes::from_static(b"defg"));
/// assert_eq!(cap.into_bytes(), b"defg".to_vec());
/// ```
#[derive(Debug, Default)]
pub struct TailCapture {
    limit: usize,
    parts: VecDeque<Bytes>,
    len: usize,
    dropped: bool,
}

impl TailCapture {
    /// 新建（`limit = 0` 表示不捕获：`push` 全部丢弃，`into_bytes` 恒为空）
    ///
    /// # 参数
    /// - `limit`：最多保留的字节数（尾部）。
    ///
    /// # 返回值
    /// 捕获器实例。
    pub fn new(limit: usize) -> Self {
        Self {
            limit,
            parts: VecDeque::new(),
            len: 0,
            dropped: false,
        }
    }

    /// 追加一块（`Bytes` 是引用计数，clone 不复制数据）
    ///
    /// # 参数
    /// - `chunk`：新到达的字节块。
    pub fn push(&mut self, chunk: &Bytes) {
        if self.limit == 0 || chunk.is_empty() {
            return;
        }
        self.len += chunk.len();
        self.parts.push_back(chunk.clone());
        while self.len > self.limit {
            let overflow = self.len - self.limit;
            let front_len = self.parts.front().map(Bytes::len).unwrap_or(0);
            if front_len <= overflow {
                self.parts.pop_front();
                self.len -= front_len;
            } else {
                // 只留后半段（`slice` 零拷贝，不移动数据）
                let kept = self.parts.front().map(|bytes| bytes.slice(overflow..));
                if let (Some(kept), Some(slot)) = (kept, self.parts.front_mut()) {
                    *slot = kept;
                }
                self.len -= overflow;
            }
            self.dropped = true;
        }
    }

    /// 当前已捕获字节数（≤ `limit`）
    ///
    /// # 返回值
    /// 已捕获的字节数。
    pub fn len(&self) -> usize {
        self.len
    }

    /// 是否为空
    ///
    /// # 返回值
    /// 没有任何已捕获字节时为 `true`。
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// 是否因超限丢弃过头部
    ///
    /// # 返回值
    /// 曾经裁掉过头部字节时为 `true`（调用方据此标记「内容不完整」）。
    pub fn dropped(&self) -> bool {
        self.dropped
    }

    /// 取出捕获内容（拼接成一段；只在这里做一次拷贝）
    ///
    /// # 返回值
    /// 按到达顺序拼接的字节（长度 ≤ `limit`）。
    pub fn into_bytes(self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.len);
        for part in &self.parts {
            out.extend_from_slice(part);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 未超限：内容全部保留，顺序不变
    #[test]
    fn keeps_everything_below_limit() {
        let mut cap = TailCapture::new(1024);
        cap.push(&Bytes::from_static(b"abc"));
        cap.push(&Bytes::from_static(b"def"));

        assert_eq!(cap.len(), 6);
        assert!(!cap.dropped());
        assert!(!cap.is_empty());
        assert_eq!(cap.into_bytes(), b"abcdef".to_vec());
    }

    /// 超限：只留尾部，且标记 dropped
    #[test]
    fn keeps_only_tail_when_over_limit() {
        let mut cap = TailCapture::new(4);
        cap.push(&Bytes::from_static(b"abc"));
        cap.push(&Bytes::from_static(b"defg"));

        assert!(cap.dropped(), "超过上限必须标记丢弃过头部");
        assert_eq!(cap.len(), 4);
        assert_eq!(cap.into_bytes(), b"defg".to_vec());
    }

    /// 单块比上限大：裁到尾部 `limit` 字节（不能整块丢掉、也不能超限）
    #[test]
    fn single_chunk_larger_than_limit_keeps_tail() {
        let mut cap = TailCapture::new(3);
        cap.push(&Bytes::from_static(b"0123456789"));

        assert!(cap.dropped());
        assert_eq!(cap.len(), 3);
        assert_eq!(cap.into_bytes(), b"789".to_vec());
    }

    /// `limit = 0`：不捕获（空结果、不算丢弃）
    #[test]
    fn zero_limit_captures_nothing() {
        let mut cap = TailCapture::new(0);
        cap.push(&Bytes::from_static(b"anything"));

        assert!(cap.is_empty());
        assert!(!cap.dropped());
        assert!(cap.into_bytes().is_empty());
    }

    /// 空块：不改变长度（服务端可能发空 data 帧）
    #[test]
    fn empty_chunk_is_noop() {
        let mut cap = TailCapture::new(8);
        cap.push(&Bytes::from_static(b""));
        cap.push(&Bytes::new());

        assert!(cap.is_empty());
        assert!(!cap.dropped());
    }
}
