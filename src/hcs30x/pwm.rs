//! HCS30x 的 **PWM 脉冲层**（编码/解码），配合 [`super`] 的载荷层使用。
//!
//! 规则取自 Flipper Zero 的 KeeLoq 收/发实现（`keeloq.c` + `blocks/decoder.c`）：
//!
//! - **前导**：至少 3 组 `(短高, 短低)`（参考实现发 11 组）；
//! - **同步**：`短高` + `10 × 短低`；
//! - **数据位**：`1` → `短高 + 长低`；`0` → `长高 + 短低`；
//! - **位序**：64 位组合字 `fix << 32 | hop` 的 **bit0 先发**（LSB first）；
//! - 默认时基 `短 = 400 µs`、`长 = 800 µs`、容差 `±140 µs`（不同遥控器可能不同，用 [`Timings`] 调）。
//!
//! 只做**脉冲序列 ⇄ 64 位字**，不做射频解调/AGC；Manchester 变体未实现。

/// 时基与容差（微秒）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timings {
    pub short_us: u32,
    pub long_us: u32,
    pub delta_us: u32,
}

impl Default for Timings {
    fn default() -> Self {
        Self {
            short_us: 400,
            long_us: 800,
            delta_us: 140,
        }
    }
}

/// 一个电平段：`high` 为真表示高电平。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pulse {
    pub high: bool,
    pub duration_us: u32,
}

/// 一帧最大脉冲数：前导 11×2 + 同步 2 + 数据 64×2。
pub const MAX_PULSES: usize = 11 * 2 + 2 + 64 * 2;

/// 解码结果：64 位组合字（`fix << 32 | hop`）与有效位数（恒为 64）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Decoded {
    pub word: u64,
    pub bits: u8,
}

#[inline]
fn near(a: u32, b: u32, delta: u32) -> bool {
    a.abs_diff(b) <= delta
}

/// 把 64 位组合字编码成 PWM 脉冲序列（写入调用方缓冲；长度不足返回 `None`）。
pub fn encode_into(word: u64, t: Timings, out: &mut [Pulse]) -> Option<usize> {
    if out.len() < MAX_PULSES {
        return None;
    }
    let mut n = 0usize;

    // 前导：11 组 (短高, 短低)
    for _ in 0..11 {
        out[n] = Pulse {
            high: true,
            duration_us: t.short_us,
        };
        n += 1;
        out[n] = Pulse {
            high: false,
            duration_us: t.short_us,
        };
        n += 1;
    }

    // 同步：短高 + 10×短低
    out[n] = Pulse {
        high: true,
        duration_us: t.short_us,
    };
    n += 1;
    out[n] = Pulse {
        high: false,
        duration_us: t.short_us * 10,
    };
    n += 1;

    // 数据：bit0 先发
    for i in 0..64 {
        let one = (word >> i) & 1 == 1;
        if one {
            out[n] = Pulse {
                high: true,
                duration_us: t.short_us,
            };
            n += 1;
            out[n] = Pulse {
                high: false,
                duration_us: t.long_us,
            };
            n += 1;
        } else {
            out[n] = Pulse {
                high: true,
                duration_us: t.long_us,
            };
            n += 1;
            out[n] = Pulse {
                high: false,
                duration_us: t.short_us,
            };
            n += 1;
        }
    }
    Some(n)
}

/// 便捷版：返回一帧的脉冲序列。
pub fn encode(word: u64, t: Timings) -> Vec<Pulse> {
    let mut out = vec![
        Pulse {
            high: false,
            duration_us: 0
        };
        MAX_PULSES
    ];
    match encode_into(word, t, &mut out) {
        Some(n) => {
            out.truncate(n);
            out
        }
        None => Vec::new(),
    }
}

/// 从脉冲序列解码出一帧（找不到前导/同步、或数据不足 64 位都返回 `None`）。
pub fn decode(pulses: &[Pulse], t: Timings) -> Option<Decoded> {
    // 1) 找前导 + 同步头
    let mut i = 0usize;
    let mut pre: u32 = 0;
    let mut found = false;
    while i + 1 < pulses.len() {
        let a = pulses[i];
        let b = pulses[i + 1];
        if !a.high || !near(a.duration_us, t.short_us, t.delta_us) {
            i += 1;
            pre = 0;
            continue;
        }
        if !b.high && near(b.duration_us, t.short_us, t.delta_us) {
            pre += 1;
            i += 2;
            continue;
        }
        if !b.high && near(b.duration_us, t.short_us * 10, t.delta_us * 10) && pre >= 3 {
            found = true;
            i += 2;
            break;
        }
        i += 1;
        pre = 0;
    }
    if !found {
        return None;
    }

    // 2) 读 64 位：先收到的进高位（与 Flipper `add_bit` 同口径）
    let mut raw: u64 = 0;
    for n in 0..64u8 {
        _ = n;
        if i + 1 >= pulses.len() {
            return None;
        }
        let hi = pulses[i];
        let lo = pulses[i + 1];
        if !hi.high || lo.high {
            return None;
        }
        let one = near(hi.duration_us, t.short_us, t.delta_us)
            && near(lo.duration_us, t.long_us, t.delta_us);
        let zero = near(hi.duration_us, t.long_us, t.delta_us)
            && near(lo.duration_us, t.short_us, t.delta_us);
        if !one && !zero {
            return None;
        }
        raw = (raw << 1) | u64::from(one);
        i += 2;
    }

    // 3) 收到的位序与「LSB 先发」相反，按参考实现同样反转回来
    Some(Decoded {
        word: raw.reverse_bits(),
        bits: 64,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hcs30x::Frame;

    #[test]
    fn roundtrip() {
        let word: u64 = 0x2B0C_0D0E_FC94_4CD9;
        let enc = encode(word, Timings::default());
        assert_eq!(MAX_PULSES, enc.len());
        let got = decode(&enc, Timings::default()).unwrap();
        assert_eq!(word, got.word);
        assert_eq!(64, got.bits);
    }

    #[test]
    fn preamble_sync_and_first_bit_shape() {
        // word 的 bit0 = 1（0x…D9 的最低位为 1）
        let enc = encode(0x2B0C_0D0E_FC94_4CD9, Timings::default());
        assert!(enc[0].high);
        assert_eq!(400, enc[0].duration_us);
        assert!(!enc[1].high);
        assert_eq!(400, enc[1].duration_us);
        // 同步：第 23 个是高，第 24 个是 4000 的低
        assert!(enc[22].high);
        assert_eq!(400, enc[22].duration_us);
        assert!(!enc[23].high);
        assert_eq!(4000, enc[23].duration_us);
        // 首位 = 1 → 短高 + 长低
        assert!(enc[24].high);
        assert_eq!(400, enc[24].duration_us);
        assert!(!enc[25].high);
        assert_eq!(800, enc[25].duration_us);
    }

    #[test]
    fn jitter_within_delta_ok_beyond_fails() {
        let word: u64 = 0x0123_4567_89AB_CDEF;
        let enc = encode(word, Timings::default());

        let jittered: Vec<Pulse> = enc
            .iter()
            .enumerate()
            .map(|(idx, p)| Pulse {
                high: p.high,
                duration_us: if idx % 2 == 0 {
                    p.duration_us + 100
                } else {
                    p.duration_us - 100
                },
            })
            .collect();
        assert_eq!(word, decode(&jittered, Timings::default()).unwrap().word);

        let too_much: Vec<Pulse> = enc
            .iter()
            .enumerate()
            .map(|(idx, p)| Pulse {
                high: p.high,
                duration_us: if idx % 2 == 0 {
                    p.duration_us + 200
                } else {
                    p.duration_us - 200
                },
            })
            .collect();
        assert!(decode(&too_much, Timings::default()).is_none());
    }

    #[test]
    fn truncated_no_sync_and_empty_return_none() {
        let enc = encode(0x2B0C_0D0E_FC94_4CD9, Timings::default());
        assert!(decode(&enc[..enc.len() - 4], Timings::default()).is_none());

        let only_pre = vec![
            Pulse {
                high: true,
                duration_us: 400
            };
            8
        ];
        assert!(decode(&only_pre, Timings::default()).is_none());
        assert!(decode(&[], Timings::default()).is_none());
    }

    #[test]
    fn roundtrip_with_payload_layer() {
        let frame = Frame {
            fix: crate::hcs30x::Fix {
                button: 1,
                serial: 0x0A0B_02AB,
            },
            hop: 0xFC94_4CD9,
        };
        let enc = encode(frame.word64(), Timings::default());
        let got = decode(&enc, Timings::default()).unwrap();
        assert_eq!(frame, Frame::from_word64(got.word));
    }
}
