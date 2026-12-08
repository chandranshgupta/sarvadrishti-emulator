//! x86-64 MMIO instruction decoder (`sarvadrishti-hv` ke liye).
//!
//! WHPX `MemoryAccess` exit par `InstructionBytes` aksar khali deta hai,
//! isliye hum guest `RIP` se max 15 bytes padhkar `mov` / `movzx` decode karte hain.

/// x86-64 general-purpose register index (0..15: RAX..R15).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Reg(pub u8);

/// Decoded MMIO operation: load (guest reads MMIO -> reg) ya store (guest writes reg/imm -> MMIO).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MmioOp {
    /// Guest ne MMIO se `size` bytes padhkar `reg` me likhe (`mov reg, [mem]` ya `movzx`).
    Load { reg: Reg, size: u8 },
    /// Guest ne `reg` ke `size` bytes MMIO me likhe (`mov [mem], reg`).
    StoreReg { reg: Reg, size: u8 },
    /// Guest ne immediate value `imm` (`size` bytes) MMIO me likha (`mov [mem], imm`).
    StoreImm { imm: u64, size: u8 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DecodedMmio {
    pub op: MmioOp,
    /// RIP aage badhane ke liye poori instruction ki byte length.
    pub len: u8,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecodeError {
    Truncated,
    UnsupportedOpcode(u8),
    UnsupportedTwoByteOpcode(u8),
    InvalidModRm,
}

/// Guest `RIP` par rakhe bytes (max 15) me se MMIO `mov` / `movzx` decode karta hai.
pub fn decode_mmio(bytes: &[u8]) -> Result<DecodedMmio, DecodeError> {
    let mut idx = 0usize;
    let mut op_size_16 = false;
    let mut rex: u8 = 0;

    // Legacy prefixes (66h operand-size override) aur REX (0x40..0x4F) padho.
    while idx < bytes.len() {
        let b = bytes[idx];
        if b == 0x66 {
            op_size_16 = true;
            idx += 1;
        } else if (0x40..=0x4F).contains(&b) {
            rex = b;
            idx += 1;
        } else {
            break;
        }
    }

    let rex_w = (rex & 0x08) != 0;
    let rex_r = if (rex & 0x04) != 0 { 8u8 } else { 0 };
    let rex_b = if (rex & 0x01) != 0 { 8u8 } else { 0 };

    let opcode = *bytes.get(idx).ok_or(DecodeError::Truncated)?;
    idx += 1;

    let default_size = if rex_w {
        8
    } else if op_size_16 {
        2
    } else {
        4
    };

    // 2-byte opcode (`0F B6` / `0F B7` = movzx)
    if opcode == 0x0F {
        let op2 = *bytes.get(idx).ok_or(DecodeError::Truncated)?;
        idx += 1;
        let mem_size = match op2 {
            0xB6 => 1u8,
            0xB7 => 2u8,
            other => return Err(DecodeError::UnsupportedTwoByteOpcode(other)),
        };
        let (reg_field, insn_end) = parse_modrm_mem(bytes, idx, rex_r)?;
        return Ok(DecodedMmio {
            op: MmioOp::Load {
                reg: Reg(reg_field),
                size: mem_size,
            },
            len: insn_end as u8,
        });
    }

    match opcode {
        // MOV r/m8, r8 (0x88) | MOV r/m, r (0x89)
        0x88 | 0x89 => {
            let size = if opcode == 0x88 { 1 } else { default_size };
            let (reg_field, insn_end) = parse_modrm_mem(bytes, idx, rex_r)?;
            Ok(DecodedMmio {
                op: MmioOp::StoreReg {
                    reg: Reg(reg_field),
                    size,
                },
                len: insn_end as u8,
            })
        }
        // MOV r8, r/m8 (0x8A) | MOV r, r/m (0x8B)
        0x8A | 0x8B => {
            let size = if opcode == 0x8A { 1 } else { default_size };
            let (reg_field, insn_end) = parse_modrm_mem(bytes, idx, rex_r)?;
            Ok(DecodedMmio {
                op: MmioOp::Load {
                    reg: Reg(reg_field),
                    size,
                },
                len: insn_end as u8,
            })
        }
        // MOV r/m8, imm8 (0xC6 /0) | MOV r/m, imm32 (0xC7 /0)
        0xC6 | 0xC7 => {
            let size = if opcode == 0xC6 { 1 } else { default_size };
            let imm_len = if opcode == 0xC6 {
                1usize
            } else if op_size_16 && !rex_w {
                2usize
            } else {
                4usize
            };
            let (reg_field, after_mem) = parse_modrm_mem(bytes, idx, 0)?;
            if (reg_field & 0x07) != 0 {
                return Err(DecodeError::InvalidModRm);
            }
            if after_mem + imm_len > bytes.len() {
                return Err(DecodeError::Truncated);
            }
            let mut imm = 0u64;
            for i in 0..imm_len {
                imm |= (bytes[after_mem + i] as u64) << (i * 8);
            }
            // 64-bit `mov qword ptr [mem], imm32` sign-extend hota hai.
            if rex_w && imm_len == 4 && (imm & 0x8000_0000) != 0 {
                imm |= 0xFFFF_FFFF_0000_0000;
            }
            let _ = rex_b; // SIB/ModRM length ke liye base bit length nahi badalta
            Ok(DecodedMmio {
                op: MmioOp::StoreImm { imm, size },
                len: (after_mem + imm_len) as u8,
            })
        }
        other => Err(DecodeError::UnsupportedOpcode(other)),
    }
}

/// ModR/M + optional SIB + displacement parse karke `(reg_with_rex_r, next_offset)` deta hai.
fn parse_modrm_mem(bytes: &[u8], offset: usize, rex_r: u8) -> Result<(u8, usize), DecodeError> {
    let modrm = *bytes.get(offset).ok_or(DecodeError::Truncated)?;
    let mut pos = offset + 1;

    let mod_bits = modrm >> 6;
    let reg_bits = ((modrm >> 3) & 0x07) | rex_r;
    let rm_bits = modrm & 0x07;

    if mod_bits == 0b11 {
        // Register-to-register instruction MMIO exit nahi kar sakti.
        return Err(DecodeError::InvalidModRm);
    }

    let mut has_sib = false;
    let mut sib_base = 0u8;
    if rm_bits == 0b100 {
        let sib = *bytes.get(pos).ok_or(DecodeError::Truncated)?;
        pos += 1;
        has_sib = true;
        sib_base = sib & 0x07;
    }

    let disp_len = match mod_bits {
        0b00 => {
            if rm_bits == 0b101 || (has_sib && sib_base == 0b101) {
                4
            } else {
                0
            }
        }
        0b01 => 1,
        0b10 => 4,
        _ => unreachable!(),
    };

    if pos + disp_len > bytes.len() {
        return Err(DecodeError::Truncated);
    }
    pos += disp_len;
    Ok((reg_bits, pos))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_mov_r32_mem_and_store_r32() {
        // 8b 02 -> mov eax, [rdx]
        let d = decode_mmio(&[0x8B, 0x02]).unwrap();
        assert_eq!(d.len, 2);
        assert_eq!(
            d.op,
            MmioOp::Load {
                reg: Reg(0),
                size: 4
            }
        );

        // 44 89 64 24 10 -> mov [rsp+0x10], r12d
        let s = decode_mmio(&[0x44, 0x89, 0x64, 0x24, 0x10]).unwrap();
        assert_eq!(s.len, 5);
        assert_eq!(
            s.op,
            MmioOp::StoreReg {
                reg: Reg(12),
                size: 4
            }
        );
    }

    #[test]
    fn decodes_mov_mem_imm_and_rex_w() {
        // 48 c7 00 ff ff ff ff -> mov qword ptr [rax], -1
        let s = decode_mmio(&[0x48, 0xC7, 0x00, 0xFF, 0xFF, 0xFF, 0xFF]).unwrap();
        assert_eq!(s.len, 7);
        assert_eq!(
            s.op,
            MmioOp::StoreImm {
                imm: u64::MAX,
                size: 8
            }
        );
    }

    #[test]
    fn decodes_movzx_and_16bit_prefix() {
        // 0f b6 43 04 -> movzx eax, byte ptr [rbx+4]
        let z = decode_mmio(&[0x0F, 0xB6, 0x43, 0x04]).unwrap();
        assert_eq!(z.len, 4);
        assert_eq!(
            z.op,
            MmioOp::Load {
                reg: Reg(0),
                size: 1
            }
        );

        // 66 89 08 -> mov word ptr [rax], cx
        let w = decode_mmio(&[0x66, 0x89, 0x08]).unwrap();
        assert_eq!(w.len, 3);
        assert_eq!(
            w.op,
            MmioOp::StoreReg {
                reg: Reg(1),
                size: 2
            }
        );
    }
}
