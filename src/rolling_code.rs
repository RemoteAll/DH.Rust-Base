//! 滚动码（rolling code）防重放校验器 —— 配合 [`crate::keeloq`] 的密码原语使用。
//!
//! KeeLoq 只保证「码不可伪造」，**不负责**「同一个码不许用第二次」。接收端必须自己维护
//! 每台遥控器的计数器状态，否则抓到一次空中码重放就能开门。本模块就是这个状态机：
//!
//! - **前跳** `counter == last + 1 .. last + window` → 接受，并推进 `last`；
//! - **迟到** 窗口内、但从未出现过的旧码（无线乱序）→ 接受，**不**推进 `last`；
//! - **重放** 同一个码第二次到达（窗口内已出现过，或等于 `last`）→ 拒绝；
//! - **超窗** 落后超过窗口 / 前跳超过窗口 → 拒绝（可能是拙劣的暴力试码）；
//! - **锁定** 连续失败达到 `max_fails` → 冻结 `lock_secs` 秒（期间合法码也拒绝）。
//!
//! 16 位计数器按**模 2^16** 计算距离（HCS30x 的计数器就是 16 位，会环绕）。
//!
//! 状态机零分配：窗口 ≤ 32 时用一个 `u64` 位图（bit0 = `last`，bit k = `last - k`）。
//!
//! ```
//! use dhrust::{keeloq, rolling_code};
//!
//! let mut v = rolling_code::Verifier::new(rolling_code::Config::default());
//! let hop = 0x1234_5678u32; // 空中收到的跳码
//! let key = 0x5CEC_A28E_550F_5971u64;
//! let plain = keeloq::decrypt32(hop, key);
//! let counter = plain as u16;
//! match v.verify(counter, 0) {
//!     rolling_code::Decision::Accepted => { /* 开门 */ }
//!     rolling_code::Decision::Replayed | rolling_code::Decision::OutOfWindow => { /* 记审计 */ }
//!     rolling_code::Decision::Locked => { /* 直接忽略 */ }
//! }
//! ```
//!
//! **首次使用**：未初始化时第一次 [`Verifier::verify`] 一律接受并记录。接收端重启后必须
//! 用 [`Verifier::restore`] 回填 `last`，否则「重启即信任第一帧」会被重放利用。

/// 校验结论。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    /// 合法新码（前跳或窗口内的迟到码），可以执行动作
    Accepted,
    /// 同一个码第二次到达
    Replayed,
    /// 落后超过窗口，或前跳超过窗口
    OutOfWindow,
    /// 连续失败过多，处于锁定期
    Locked,
}

/// 参数（`window` 会被夹到 1..=32：位图只有 64 位，且窗口开太大等于给重放留门）。
#[derive(Debug, Clone, Copy)]
pub struct Config {
    /// 接受的最大前跳步数 / 迟到窗口（建议 16~32）
    pub window: u16,
    /// 连续失败多少次后锁定（0 = 永不锁定）
    pub max_fails: u32,
    /// 锁定时长（秒）
    pub lock_secs: u64,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            window: 16,
            max_fails: 5,
            lock_secs: 60,
        }
    }
}

/// 每台遥控器一个实例（跟着设备记录一起持久化）。
#[derive(Debug, Clone)]
pub struct Verifier {
    window: u16,
    max_fails: u32,
    lock_secs: u64,
    /// 最近一次被接受的计数器
    last: u16,
    /// 位图：bit0 = `last`，bit k = `last - k`（k < window）
    seen: u64,
    /// 是否已见过第一个合法码
    initialized: bool,
    /// 连续失败次数（成功即清零）
    fails: u32,
    /// 锁定截止时间（unix 秒）
    lock_until: u64,
}

impl Verifier {
    pub fn new(cfg: Config) -> Self {
        Self {
            window: cfg.window.clamp(1, 32),
            max_fails: cfg.max_fails,
            lock_secs: cfg.lock_secs,
            last: 0,
            seen: 0,
            initialized: false,
            fails: 0,
            lock_until: 0,
        }
    }

    /// 从持久化状态恢复（接收端重启后必须调用，否则会被「首帧即信任」绕过）。
    pub fn restore(last: u16) -> Self {
        Self::restore_with(Config::default(), last)
    }

    /// 同上，但用自定义参数恢复（窗口/锁定策略必须与掉电前一致）。
    pub fn restore_with(cfg: Config, last: u16) -> Self {
        Self {
            last,
            seen: 1, // 只知 last 本身已用过；窗口内更早的码视为未知（会在 verify 中按迟到处理）
            initialized: true,
            ..Self::new(cfg)
        }
    }

    /// 校验一个（已解密出的）16 位计数器。
    pub fn verify(&mut self, counter: u16, now_secs: u64) -> Decision {
        // 锁定期：到点自动解除（失败计数一并清零，避免解锁后一次失败就再锁）
        if self.lock_until != 0 && now_secs >= self.lock_until {
            self.lock_until = 0;
            self.fails = 0;
        }
        if now_secs < self.lock_until {
            return Decision::Locked;
        }

        if !self.initialized {
            self.initialized = true;
            self.last = counter;
            self.seen = 1;
            self.fails = 0;
            return Decision::Accepted;
        }

        // 模 2^16 的前跳距离（含环绕）
        let forward = counter.wrapping_sub(self.last);
        if forward == 0 {
            return self.fail(Decision::Replayed, now_secs);
        }

        if forward <= self.window {
            // 前跳：位图整体左移 forward 位（老记录随窗口滚出），新位置标记为已用。
            // 被跳过的中间值保持「未出现」，允许它们稍后迟到到达（无线乱序）。
            self.seen = (self.seen << forward) | 1;
            self.last = counter;
            self.fails = 0;
            return Decision::Accepted;
        }

        // 窗口内的迟到码：距离在 (0, window) 之内，且从未出现过才接受（不推进 last）
        let behind = self.last.wrapping_sub(counter);
        if behind > 0 && behind < self.window {
            let mask = 1u64 << behind;
            if self.seen & mask != 0 {
                return self.fail(Decision::Replayed, now_secs);
            }
            self.seen |= mask;
            self.fails = 0;
            return Decision::Accepted;
        }

        // 落后超窗 / 前跳超窗：都按可疑处理
        self.fail(Decision::OutOfWindow, now_secs)
    }

    /// 最近一次被接受的计数器（持久化用）。
    pub fn last_accepted(&self) -> u16 {
        self.last
    }

    /// 是否处于锁定期（只读查询，不推进状态）。
    pub fn is_locked(&self, now_secs: u64) -> bool {
        self.lock_until != 0 && now_secs < self.lock_until
    }

    fn fail(&mut self, decision: Decision, now_secs: u64) -> Decision {
        if self.max_fails > 0 {
            self.fails = self.fails.saturating_add(1);
            if self.fails >= self.max_fails && self.lock_secs > 0 {
                self.lock_until = now_secs.saturating_add(self.lock_secs);
            }
        }
        decision
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keeloq;

    #[test]
    fn first_accept_sequence_and_replay() {
        let mut v = Verifier::new(Config::default());
        assert_eq!(Decision::Accepted, v.verify(100, 0));
        assert_eq!(Decision::Accepted, v.verify(101, 0));
        assert_eq!(Decision::Accepted, v.verify(102, 0));
        assert_eq!(102, v.last_accepted());
        assert_eq!(Decision::Replayed, v.verify(102, 0));
        assert_eq!(Decision::Replayed, v.verify(101, 0));
        assert_eq!(Decision::Replayed, v.verify(100, 0));
    }

    #[test]
    fn forward_window_and_out_of_window() {
        let mut v = Verifier::new(Config {
            window: 16,
            ..Config::default()
        });
        v.verify(100, 0);
        assert_eq!(Decision::Accepted, v.verify(116, 0)); // 跳 16（= window）
        assert_eq!(116, v.last_accepted());
        assert_eq!(Decision::OutOfWindow, v.verify(133, 0)); // 跳 17
        assert_eq!(Decision::OutOfWindow, v.verify(99, 0)); // 落后 17
    }

    #[test]
    fn late_arrival_within_window() {
        let mut v = Verifier::new(Config {
            window: 16,
            ..Config::default()
        });
        v.verify(100, 0);
        v.verify(105, 0); // 前跳 5：101..104 视为「未出现」
        assert_eq!(105, v.last_accepted());
        assert_eq!(Decision::Accepted, v.verify(101, 0)); // 迟到但没见过
        assert_eq!(105, v.last_accepted()); // last 不回退
        assert_eq!(Decision::Replayed, v.verify(101, 0));
    }

    #[test]
    fn bitmap_rolls_out_of_window() {
        let mut v = Verifier::new(Config {
            window: 16,
            ..Config::default()
        });
        v.verify(100, 0);
        for c in 100..116 {
            assert_eq!(Decision::Accepted, v.verify(c + 1, 0));
        }
        assert_eq!(116, v.last_accepted());
        assert_eq!(Decision::OutOfWindow, v.verify(100, 0));
        assert_eq!(Decision::Replayed, v.verify(116, 0));
    }

    #[test]
    fn u16_wraparound() {
        let mut v = Verifier::new(Config {
            window: 16,
            ..Config::default()
        });
        v.verify(65530, 0);
        assert_eq!(Decision::Accepted, v.verify(5, 0)); // 环绕后前跳 11
        assert_eq!(5, v.last_accepted());
        assert_eq!(Decision::Replayed, v.verify(65530, 0));
        assert_eq!(Decision::Accepted, v.verify(65529, 0)); // 落后 12 且未见过
    }

    #[test]
    fn lockout_and_expiry() {
        let mut v = Verifier::new(Config {
            window: 16,
            max_fails: 3,
            lock_secs: 60,
        });
        v.verify(100, 1000);
        v.verify(500, 1000); // fail 1
        v.verify(100, 1000); // fail 2
        assert_eq!(Decision::OutOfWindow, v.verify(700, 1000)); // fail 3 → 锁定
        assert_eq!(Decision::Locked, v.verify(101, 1000));
        assert_eq!(Decision::Locked, v.verify(101, 1059));
        assert!(v.is_locked(1059));
        assert_eq!(Decision::Accepted, v.verify(101, 1060));
        assert!(!v.is_locked(1060));
        assert_eq!(Decision::OutOfWindow, v.verify(1000, 1060));
        assert_eq!(Decision::Accepted, v.verify(102, 1060));
    }

    #[test]
    fn success_resets_fail_count() {
        let mut v = Verifier::new(Config {
            window: 16,
            max_fails: 3,
            lock_secs: 60,
        });
        v.verify(100, 0);
        v.verify(500, 0);
        v.verify(500, 0);
        assert_eq!(Decision::Accepted, v.verify(101, 0));
        v.verify(500, 0);
        assert_eq!(Decision::Accepted, v.verify(102, 0));
    }

    #[test]
    fn window_is_clamped() {
        assert_eq!(
            1,
            Verifier::new(Config {
                window: 0,
                ..Config::default()
            })
            .window
        );
        assert_eq!(
            32,
            Verifier::new(Config {
                window: 500,
                ..Config::default()
            })
            .window
        );
    }

    #[test]
    fn restore_remembers_last() {
        let mut v = Verifier::restore(200);
        assert_eq!(Decision::Replayed, v.verify(200, 0));
        assert_eq!(Decision::Accepted, v.verify(201, 0));
        assert_eq!(Decision::OutOfWindow, v.verify(100, 0));
    }

    #[test]
    fn integration_with_keeloq() {
        let key: u64 = 0x5CEC_A28E_550F_5971;
        let mut v = Verifier::new(Config::default());
        let mut counter: u16 = 7;
        for _ in 0..3 {
            let fix: u32 = (1u32 << 28) | (0x2ABu32 << 16) | counter as u32;
            let hop = keeloq::encrypt32(fix, key);
            let plain = keeloq::decrypt32(hop, key);
            assert_eq!(fix, plain);
            assert_eq!(Decision::Accepted, v.verify(plain as u16, 0));
            counter += 1;
        }
        // 重放最后一帧
        let fix: u32 = (1u32 << 28) | (0x2ABu32 << 16) | (counter - 1) as u32;
        let plain = keeloq::decrypt32(keeloq::encrypt32(fix, key), key);
        assert_eq!(Decision::Replayed, v.verify(plain as u16, 0));
    }
}
