//! HCS30x（Microchip KeeLoq 遥控）**载荷层**：明文 `fix`、32 位跳码 `hop` 与
//! 序列号 / 按键 / 计数器的拆分合并。
//!
//! ## 已核实的语义（对照 Flipper Zero `lib/subghz/protocols/keeloq_common.c` 与其 keeloq 解码器）
//!
//! - 空中明文 `fix`（32 位）= `按键(4 位) << 28 | 序列号低 28 位`；
//! - 跳码 `hop`（32 位）= `encrypt32( 按键(4)<<28 | (序列号低 10 位)<<16 | 计数器(16), 设备密钥 )`；
//! - 接收端解密后：`按键 = plain >> 28`、`判别位 = (plain >> 16) & 0x3FF`、`计数器 = plain & 0xFFFF`；
//!   HCS200 只有 8 位判别位（`& 0xFF`），HCS300/301 是 10 位（判别位为 0 也算匹配）。
//!
//! ## 明确**不包含**的部分（不猜）
//!
//! RF 层：23 位前导、10 位同步头、PWM（te / 2te）或 Manchester 编码，以及 66 位数据段
//! （hop + serial + function + VLOW + RPT）的**位序** —— 这些随遥控器型号与接收芯片/波形而异，
//! 必须按实测确定；本模块只保证「字段 = 位区间」这一层，位序确认后在其上叠加即可。
//!
//! ```no_run
//! use dhrust::{hcs30x, rolling_code};
//!
//! let key = 0x5CEC_A28E_550F_5971u64;
//! // 发送端：从 fix + 计数器造一帧跳码
//! let fix = hcs30x::Fix { button: 1, serial: 0x2AB };
//! let plain = hcs30x::HopPlain { button: fix.button, serial_low: fix.serial as u16, counter: 7 };
//! let hop = plain.encode(key);
//! // 接收端：解密 → 校验判别位 → 计数器交给 rolling 防重放
//! let got = hcs30x::HopPlain::decode(hop, key);
//! let mut verifier = rolling_code::Verifier::new(rolling_code::Config::default());
//! if hcs30x::serial_matches(fix, got) {
//!     let _ = verifier.verify(got.counter, 0);
//! }
//! ```

use crate::keeloq;

/// PWM 脉冲层（前导 / 同步 / 数据位的时序编码与解码）。
pub mod pwm;

/// 序列号掩码（28 位）
pub const SERIAL_MASK: u32 = 0x0FFF_FFFF;
/// 10 位判别位掩码（HCS300/301）
pub const DISCRIMINATOR_MASK: u32 = 0x3FF;
/// 8 位判别位掩码（HCS200 兼容）
pub const DISCRIMINATOR_MASK8: u32 = 0xFF;
/// 计数器掩码
pub const COUNTER_MASK: u32 = 0xFFFF;

/// 空中明文部分：按键 + 28 位序列号。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fix {
    /// 按键（4 位，0..=15）
    pub button: u8,
    /// 序列号（只取低 28 位；高位会被忽略）
    pub serial: u32,
}

impl Fix {
    pub fn from_bits(raw: u32) -> Self {
        Self {
            button: (raw >> 28) as u8,
            serial: raw & SERIAL_MASK,
        }
    }

    pub fn bits(&self) -> u32 {
        (((self.button as u32) & 0xF) << 28) | (self.serial & SERIAL_MASK)
    }
}

/// 跳码的明文结构（[`keeloq::decrypt32`] 的结果）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HopPlain {
    /// 按键（4 位）
    pub button: u8,
    /// 序列号判别位（10 位；HCS200 只用低 8 位）
    pub serial_low: u16,
    /// 滚动计数器（16 位，会环绕）
    pub counter: u16,
}

impl HopPlain {
    /// 拼成 32 位跳码明文（未经加密）。
    pub fn plain_bits(&self) -> u32 {
        (((self.button as u32) & 0xF) << 28)
            | (((self.serial_low as u32) & DISCRIMINATOR_MASK) << 16)
            | (self.counter as u32)
    }

    /// 加密成空中跳码。
    pub fn encode(&self, key: u64) -> u32 {
        keeloq::encrypt32(self.plain_bits(), key)
    }

    /// 从空中跳码解密出各字段（**不含合法性判断**：调用方还要核对判别位与计数器）。
    pub fn decode(hop: u32, key: u64) -> Self {
        let plain = keeloq::decrypt32(hop, key);
        Self {
            button: (plain >> 28) as u8,
            serial_low: ((plain >> 16) & DISCRIMINATOR_MASK) as u16,
            counter: (plain & COUNTER_MASK) as u16,
        }
    }
}

/// 组合帧：明文部分（按键 + 序列号）与跳码。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Frame {
    pub fix: Fix,
    pub hop: u32,
}

impl Frame {
    /// 64 位组合字 `fix << 32 | hop`（与 Flipper / 生态的解码口径一致）。
    pub fn word64(&self) -> u64 {
        (self.fix.bits() as u64) << 32 | self.hop as u64
    }

    pub fn from_word64(word: u64) -> Self {
        Self {
            fix: Fix::from_bits((word >> 32) as u32),
            hop: word as u32,
        }
    }
}

/// 判别位是否匹配：10 位（HCS300/301）或 8 位（HCS200 兼容）任一命中即可；
/// 判别位为 0 也视为匹配（与 Flipper 的 `check_decrypt` 同口径）。
pub fn serial_matches(fix: Fix, plain: HopPlain) -> bool {
    let low10 = fix.serial & DISCRIMINATOR_MASK;
    if low10 == plain.serial_low as u32 {
        return true;
    }
    let low8 = fix.serial & DISCRIMINATOR_MASK8;
    let hop8 = plain.serial_low as u32 & DISCRIMINATOR_MASK8;
    if low8 == hop8 {
        return true;
    }
    hop8 == 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rolling_code::{Config, Decision, Verifier};

    #[test]
    fn fix_roundtrip_and_masking() {
        let f = Fix::from_bits(0xF2AB_1234);
        assert_eq!(0xF, f.button);
        assert_eq!(0x02AB_1234, f.serial);
        assert_eq!(0xF2AB_1234, f.bits());

        let g = Fix {
            button: 3,
            serial: 0xFFFF_FFFF,
        };
        assert_eq!(0x3FFF_FFFF, g.bits()); // 序列号截断到 28 位
    }

    #[test]
    fn hop_plain_roundtrip() {
        let key: u64 = 0x5CEC_A28E_550F_5971;
        let plain = HopPlain {
            button: 1,
            serial_low: 0x2AB,
            counter: 7,
        };
        assert_eq!(0x12AB_0007, plain.plain_bits());

        let hop = plain.encode(key);
        let got = HopPlain::decode(hop, key);
        assert_eq!(plain, got);
    }

    #[test]
    fn serial_matching_rules() {
        let fix = Fix {
            button: 1,
            serial: 0x0A0B_02AB,
        };
        assert!(serial_matches(
            fix,
            HopPlain {
                button: 1,
                serial_low: 0x2AB,
                counter: 0
            }
        ));
        assert!(serial_matches(
            fix,
            HopPlain {
                button: 1,
                serial_low: 0x0AB,
                counter: 0
            }
        ));
        assert!(serial_matches(
            fix,
            HopPlain {
                button: 1,
                serial_low: 0,
                counter: 0
            }
        ));
        assert!(!serial_matches(
            fix,
            HopPlain {
                button: 1,
                serial_low: 0x155,
                counter: 0
            }
        ));
    }

    #[test]
    fn frame_word64_roundtrip() {
        let frame = Frame {
            fix: Fix {
                button: 2,
                serial: 0x0B0C_0D0E,
            },
            hop: 0xFC94_4CD9,
        };
        assert_eq!(0x2B0C_0D0E_FC94_4CD9, frame.word64()); // fix 在高 32 位
        assert_eq!(frame, Frame::from_word64(frame.word64()));
    }

    #[test]
    fn full_receive_flow_with_rolling() {
        let key: u64 = 0x5CEC_A28E_550F_5971;
        let fix = Fix {
            button: 1,
            serial: 0x0A0B_02AB,
        };
        let mut v = Verifier::new(Config::default());

        let mut counter: u16 = 100;
        for _ in 0..3 {
            let plain = HopPlain {
                button: fix.button,
                serial_low: fix.serial as u16,
                counter,
            };
            let hop = plain.encode(key);

            let got = HopPlain::decode(hop, key);
            assert_eq!(fix.button, got.button);
            assert!(serial_matches(fix, got));
            assert_eq!(Decision::Accepted, v.verify(got.counter, 0));
            counter += 1;
        }

        // 重放最后一帧 → 判别位仍对，但计数器已被用过
        let replay = HopPlain {
            button: fix.button,
            serial_low: fix.serial as u16,
            counter: counter - 1,
        };
        let got = HopPlain::decode(replay.encode(key), key);
        assert!(serial_matches(fix, got));
        assert_eq!(Decision::Replayed, v.verify(got.counter, 0));
    }
}
