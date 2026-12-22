mod native_5k {
    use super::super::CODE;
    use crate::gfx10::{Fields, Operand};

    fn value(operation: &Operand, registers: &[u32; 128]) -> u32 {
        match *operation {
            Operand::Scalar { code, dwords: 1 } => registers[code as usize],
            Operand::Const(code @ 128..=192) => u32::from(code - 128),
            Operand::Literal(literal) => literal,
            _ => panic!("unexpected reader operand {operation:?}"),
        }
    }

    #[test]
    fn shadow_readers_reconstruct_native_5k_columns_on_wave32_and_wave64() {
        let readers: Vec<_> = CODE
            .iter()
            .filter(|this_code| {
                this_code.words.get(1) == Some(&0x0008_0000)
                    && this_code.words.get(3) == Some(&0xbf84_0001)
            })
            .collect();
        assert_eq!(
            readers.len(),
            17,
            "all tiled-shadow reader variants must keep the ninth X bit"
        );

        for reader in readers {
            assert!(
                reader.every_host,
                "coordinate correctness must apply on both wave widths"
            );
            // Decode the actual BFE / BITCMP / conditional branch / BITSET prefix, followed by
            // a synthetic endpgm instead of the rule's jump back into the surrounding program.
            let mut raw_bytes: Vec<u8> = reader.words[..5]
                .iter()
                .flat_map(|data_word| data_word.to_le_bytes())
                .collect();
            raw_bytes.extend(0xbf81_0000u32.to_le_bytes());
            let instructions = crate::gfx10::decode(&raw_bytes).unwrap();
            assert_eq!(instructions.len(), 5);

            for wave64 in [false, true] {
                let Fields::Sop {
                    dst: Some(Operand::Scalar { code: output, .. }),
                    src: source,
                    ..
                } = instructions[0].fields(wave64)
                else {
                    panic!("expected scalar extraction")
                };
                let Operand::Scalar { code: input, .. } = source[0] else {
                    panic!("expected packed word")
                };
                assert_ne!(input, output);
                for item in [0u32, 1, 134, 135, 255] {
                    for flag_bits in [0u32, 1, 0x1234, 0x3fff] {
                        for index in 0..320u32 {
                            let packed = (index & 255)
                                | (item << 8)
                                | (flag_bits << 16)
                                | ((index & 256) << 22);
                            let mut registers = [0u32; 128];
                            registers[input as usize] = packed;
                            let mut scc = false;
                            let mut pc = 0;
                            while pc < instructions.len() {
                                let instruction = &instructions[pc];
                                match (instruction.name().unwrap(), instruction.fields(wave64)) {
                                    (
                                        "s_bfe_u32",
                                        Fields::Sop {
                                            dst: Some(Operand::Scalar { code, .. }),
                                            src: source,
                                            ..
                                        },
                                    ) => {
                                        let control = value(&source[1], &registers);
                                        let displacement = control & 31;
                                        let width = (control >> 16) & 127;
                                        assert_eq!(width, 8);
                                        registers[code as usize] = (value(&source[0], &registers)
                                            >> displacement)
                                            & ((1 << width) - 1);
                                    }
                                    ("s_bitcmp1_b32", Fields::Sop { src: source, .. }) => {
                                        scc = value(&source[0], &registers)
                                            & (1 << (value(&source[1], &registers) & 31))
                                            != 0;
                                    }
                                    ("s_cbranch_scc0", Fields::Sopp { imm }) if !scc => {
                                        let target = instruction.offset + 4 + usize::from(imm) * 4;
                                        pc = instructions
                                            .iter()
                                            .position(|this_instruction| {
                                                this_instruction.offset == target
                                            })
                                            .unwrap();
                                        continue;
                                    }
                                    ("s_cbranch_scc0", _) => {}
                                    (
                                        "s_bitset1_b32",
                                        Fields::Sop {
                                            dst: Some(Operand::Scalar { code, .. }),
                                            src: source,
                                            ..
                                        },
                                    ) => {
                                        registers[code as usize] |=
                                            1 << (value(&source[0], &registers) & 31);
                                    }
                                    ("s_endpgm", _) => break,
                                    (name, fields) => panic!("unexpected {name}: {fields:?}"),
                                }
                                pc += 1;
                            }
                            assert_eq!(
                                registers[output as usize], index,
                                "wave64={wave64}, key={:x}, x={index}, y={item}",
                                reader.fnv
                            );
                            assert_eq!(
                                registers[input as usize], packed,
                                "reader must preserve Y and material flags"
                            );
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn wide_tile_rules_preserve_existing_classification_patches() {
    let mut rules: Vec<_> = super::CODE
        .iter()
        .filter(|code| code.len == 4544 && code.fnv == 0x4fdbe2f0c8d3ea21)
        .collect();
    rules.sort_by_key(|rule| rule.from);
    assert_eq!(
        rules.len(),
        5,
        "retain all three existing classification fixes plus the two wide-tile edits"
    );
    for rule in &rules {
        assert!(rule.from < rule.to && rule.to <= rule.len);
        assert_eq!((rule.from | rule.to) & 3, 0);
        assert!(rule.words.len() * 4 <= rule.to - rule.from);
        assert!(rule.every_host);
    }
    for pair in rules.windows(2) {
        assert!(
            pair[0].to <= pair[1].from,
            "wide tile patch must not overwrite an existing fix"
        );
    }
}
