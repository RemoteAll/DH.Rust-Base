//! KeeLoq 分组密码（Microchip HCS30x 跳码遥控 / RKE 场景）。
//!
//! 结构：64 位密钥 + 528 轮非线性反馈移位寄存器。每轮取 5 个状态位组成查表索引，
//! 查 32 位真值表常量 `0x3A5C742E`（`NLF_TABLE`）；轮密钥按 `key[r % 64]` 循环取用。
//!
//! 提供两种字长（同一算法的两种落地口径）：
//! - [`encrypt64`] / [`decrypt64`]：标准 64 位分组（学术口径，状态寄存器 64 位）；
//! - [`encrypt32`] / [`decrypt32`]：HCS30x 实际报文中的 32 位跳码（hop code），
//!   与 Flipper Zero `lib/subghz/protocols/keeloq_common.c` 的
//!   `subghz_protocol_keeloq_common_encrypt/decrypt` 逐位一致。
//!
//! 配对（learning）辅助：[`normal_learning`] / [`secure_learning`]（厂商密钥 → 该遥控器的密钥）。
//!
//! 纯函数、零分配；528 轮为纯位运算，适合嵌入式与高频调用。
//! 与 `zzig`（Zig）同名模块逐位对拍（同一组基准向量）。

/// KeeLoq 固定轮数。
pub const ROUNDS: u32 = 528;
/// 非线性函数 NLF 的 32 位真值表（索引 = 5 个状态位依次组成的 0..31）。
pub const NLF_TABLE: u32 = 0x3A5C742E;

/// 加密方向的 NLF 取值：状态位 1/9/20/26/31 依次作索引 bit0..bit4。
#[inline]
fn nlf_enc(x: u64) -> u64 {
    let idx = (((x >> 1) & 1)
        | (((x >> 9) & 1) << 1)
        | (((x >> 20) & 1) << 2)
        | (((x >> 26) & 1) << 3)
        | (((x >> 31) & 1) << 4)) as u32;
    ((NLF_TABLE >> idx) & 1) as u64
}

/// 解密方向的 NLF 取值：右移 1 位后的位 0/8/19/25/30（对应锁存前的 1/9/20/26/31）。
#[inline]
fn nlf_dec(x: u64) -> u64 {
    let idx = ((x & 1)
        | (((x >> 8) & 1) << 1)
        | (((x >> 19) & 1) << 2)
        | (((x >> 25) & 1) << 3)
        | (((x >> 30) & 1) << 4)) as u32;
    ((NLF_TABLE >> idx) & 1) as u64
}

/// `msb` 为回馈位落点（32 位口径 31 / 64 位口径 63）；`mask` 为字长掩码（保持 32 位口径不越界）。
fn encrypt_core(mut x: u64, key: u64, msb: u32, mask: u64) -> u64 {
    for round in 0..ROUNDS {
        let key_bit = (key >> (round & 63)) & 1;
        // 回馈位 = 状态 bit0 ⊕ bit16 ⊕ 轮密钥位 ⊕ NLF
        let feedback = (x & 1) ^ ((x >> 16) & 1) ^ key_bit ^ nlf_enc(x);
        x = ((x >> 1) & mask) | (feedback << msb);
    }
    x
}

fn decrypt_core(mut x: u64, key: u64, msb: u32, mask: u64) -> u64 {
    for round in 0..ROUNDS {
        // 逆序取轮密钥：最后一轮（527）用 key[15]，随后 14、13 … 0、63 …
        let key_shift = 15u32.wrapping_sub(round) & 63;
        let key_bit = (key >> key_shift) & 1;
        // 右移 1 位后，加密轮里的 bit16 必然落在 bit15（与字长无关）；回馈位本身在 MSB。
        let feedback = ((x >> msb) ^ (x >> 15) ^ key_bit ^ nlf_dec(x)) & 1;
        x = ((x << 1) & mask) | feedback;
    }
    x
}

/// 加密 64 位分组（标准 KeeLoq 分组密码口径）。
pub fn encrypt64(block: u64, key: u64) -> u64 {
    encrypt_core(block, key, 63, u64::MAX)
}

/// 解密 64 位分组。
pub fn decrypt64(block: u64, key: u64) -> u64 {
    decrypt_core(block, key, 63, u64::MAX)
}

/// 加密 32 位跳码（HCS30x 报文；`hop` 通常是 `按键<<28 | 序列号低 10 位<<16 | 计数器`）。
pub fn encrypt32(hop: u32, key: u64) -> u32 {
    encrypt_core(hop as u64, key, 31, u32::MAX as u64) as u32
}

/// 解密 32 位跳码。
pub fn decrypt32(hop: u32, key: u64) -> u32 {
    decrypt_core(hop as u64, key, 31, u32::MAX as u64) as u32
}

/// 普通学习（Normal Learning）：由序列号与厂商密钥推出该遥控器的密钥。
///
/// 取序列号低 28 位，分别拼接 `0x2……`、`0x6……` 两个前缀解密，高/低 32 位合成 64 位密钥。
pub fn normal_learning(serial: u32, key: u64) -> u64 {
    let s = serial & 0x0FFF_FFFF;
    let k1 = decrypt32(s | 0x2000_0000, key);
    let k2 = decrypt32(s | 0x6000_0000, key);
    ((k2 as u64) << 32) | k1 as u64
}

/// 安全学习（Secure Learning）：序列号与随机种子分别解密，各取一半合成密钥。
pub fn secure_learning(serial: u32, seed: u32, key: u64) -> u64 {
    let k1 = decrypt32(serial & 0x0FFF_FFFF, key);
    let k2 = decrypt32(seed, key);
    ((k1 as u64) << 32) | k2 as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: u64 = 0x5CECA28E550F5971;

    #[test]
    fn roundtrip_64() {
        let blocks = [
            0x0000000000000000u64,
            0x0123456789ABCDEF,
            0xFFFFFFFFFFFFFFFF,
            0xF741E2DB00000000,
            0xDEADBEEFCAFEBABE,
        ];
        for &b in &blocks {
            assert_eq!(b, decrypt64(encrypt64(b, KEY), KEY));
            assert_eq!(b, decrypt64(encrypt64(b, 0), 0));
        }
    }

    #[test]
    fn roundtrip_32() {
        let hops = [
            0x00000000u32,
            0x12345678,
            0xFFFFFFFF,
            0x0B0A1234,
            0x8FFF0001,
        ];
        for &h in &hops {
            assert_eq!(h, decrypt32(encrypt32(h, KEY), KEY));
        }
    }

    /// 期望值来自独立 Python 实现（同一份 Flipper Zero 参考代码转写），与 zzig 同名模块共用，
    /// 用于三端对拍；同时校验两个不动点：全 0 与全 1 在对应密钥下保持不变。
    #[test]
    fn known_vectors() {
        assert_eq!(0x0000000000000000, encrypt64(0x0000000000000000, 0));
        assert_eq!(0x1FB035038319F3A7, encrypt64(0x0123456789ABCDEF, 0));
        assert_eq!(0xAEDA2FB1D787561A, encrypt64(0xFFFFFFFFFFFFFFFF, 0));
        assert_eq!(
            0xFFFFFFFFFFFFFFFF,
            encrypt64(0xFFFFFFFFFFFFFFFF, 0xFFFFFFFFFFFFFFFF)
        );
        assert_eq!(0xF76F9B821CB7371A, encrypt64(0x0000000000000000, KEY));
        assert_eq!(0xFBC320B6B40169C4, encrypt64(0x0123456789ABCDEF, KEY));
        assert_eq!(0x3A31E9FBC550B0EA, encrypt64(0xF741E2DB00000000, KEY));

        assert_eq!(0x00000000, encrypt32(0x00000000, 0));
        assert_eq!(0x4F84E711, encrypt32(0x12345678, 0));
        assert_eq!(0xFFFFFFFF, encrypt32(0xFFFFFFFF, 0xFFFFFFFFFFFFFFFF));
        assert_eq!(0xFC944CD9, encrypt32(0x00000000, KEY));
        assert_eq!(0x289CF474, encrypt32(0x12345678, KEY));
        assert_eq!(0xD02CB3C6, encrypt32(0x0B0A1234, KEY));
    }

    #[test]
    fn nlf_bit_order() {
        // 索引 0 → 0；仅 bit1 置位 → 索引 1 → 1；bit1+bit9 → 索引 3 → 1；仅 bit31 → 索引 16 → 0
        assert_eq!(0, nlf_enc(0));
        assert_eq!(1, nlf_enc(1 << 1));
        assert_eq!(1, nlf_enc((1 << 1) | (1 << 9)));
        assert_eq!(0, nlf_enc(1 << 31));
    }

    #[test]
    fn learning_vectors() {
        assert_eq!(0xB1C39B834B7AD419, normal_learning(0x0A0B0C0D, KEY));
        assert_eq!(
            0x1079078F07149FB9,
            secure_learning(0x0A0B0C0D, 0x11223344, KEY)
        );
        // 序列号超出 28 位的高位必须被忽略
        assert_eq!(
            normal_learning(0x0A0B0C0D, KEY),
            normal_learning(0xFA0B0C0D, KEY)
        );
    }
}
