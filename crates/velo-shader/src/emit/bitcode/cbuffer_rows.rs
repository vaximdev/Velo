use super::{Bin, Const, Module, Op, V};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CbufferRow {
    pub(crate) space: Option<u32>,
    pub(crate) literal: Option<u32>,
    pub(crate) feeds_a_row: bool,
}

impl Module {
    fn dx_call_of(&self, v: V) -> Option<(&str, &[V])> {
        let V::Inst(instruction) = v else { return None };
        let Op::Call(f, arguments) = &self.insts[instruction as usize].op else {
            return None;
        };
        Some((self.func_name(*f), arguments))
    }

    fn int_const_of(&self, v: V) -> Option<i64> {
        let V::Const(c) = v else { return None };
        match self.consts[c as usize].1 {
            Const::Int(int) => Some(int),
            _ => None,
        }
    }

    fn binding_space_of(&self, raw_handle: V) -> Option<u32> {
        let (name, arguments) = self.dx_call_of(raw_handle)?;
        match name {
            "dx.op.annotateHandle" => self.binding_space_of(*arguments.get(1)?),
            "dx.op.createHandleFromBinding" => {
                let V::Const(bind) = *arguments.get(1)? else {
                    return None;
                };
                let Const::Aggregate(fields) = &self.consts[bind as usize].1 else {
                    return None;
                };
                self.int_const_of(V::Const(*fields.get(2)?))
                    .map(|space| space as u32)
            }
            _ => None,
        }
    }

    pub(crate) fn cbuffer_rows(&self) -> Vec<CbufferRow> {
        let loads: Vec<(u32, V, V)> = self
            .blocks
            .iter()
            .flat_map(|block| block.body.iter().copied())
            .filter_map(|item| {
                let (name, arguments) = self.dx_call_of(V::Inst(item))?;
                if !name.starts_with("dx.op.cbufferLoadLegacy.") {
                    return None;
                }
                Some((item, *arguments.get(1)?, *arguments.get(2)?))
            })
            .collect();
        let mut row_sources = Vec::new();
        for &(_, _, table_row) in &loads {
            if let V::Inst(instruction) = table_row {
                row_sources.push(table_row);
                if let Op::Bin(Bin::Add | Bin::Or, left, right, _) =
                    self.insts[instruction as usize].op
                {
                    row_sources.extend([left, right]);
                }
            }
        }
        let feeding: Vec<u32> = row_sources
            .into_iter()
            .filter_map(|row_source| match row_source {
                V::Inst(instruction) => match self.insts[instruction as usize].op {
                    Op::Extract(V::Inst(load), _) => Some(load),
                    _ => None,
                },
                _ => None,
            })
            .collect();
        loads
            .into_iter()
            .map(|(i, raw_handle, table_row)| CbufferRow {
                space: self.binding_space_of(raw_handle),
                literal: self.int_const_of(table_row).map(|item| item as u32),
                feeds_a_row: feeding.contains(&i),
            })
            .collect()
    }
}

mod tests {
    use super::super::{Attr, Bin, Term};
    use super::CbufferRow;
    use crate::emit::shader::Shader;

    fn rows_of(build: impl FnOnce(&mut Shader, usize)) -> Vec<CbufferRow> {
        let mut shader = Shader::new(true);
        let this_entry = shader.entry;
        build(&mut shader, this_entry);
        shader.m.terminate(this_entry, Term::Ret);
        shader.m.cbuffer_rows()
    }

    #[test]
    fn a_literal_row_is_reported_with_its_binding_space() {
        let table_rows = rows_of(|s, b| {
            let flat_table_handle_result = s.flat_table_handle(1, 40);
            let table_row = s.m.i32(9);
            s.op(
                b,
                "cbufferLoadLegacy.i32",
                Attr::ReadOnly,
                s.t.cbuf_ret,
                59,
                &[flat_table_handle_result, table_row],
            );
        });
        assert_eq!(
            table_rows,
            [CbufferRow {
                space: Some(3),
                literal: Some(9),
                feeds_a_row: false
            }]
        );
    }

    #[test]
    fn a_row_past_a_loaded_zero_is_computed_and_marks_the_zero_load() {
        let table_rows = rows_of(|s, b| {
            let user = s.user_data_handle();
            let flat = s.flat_table_handle(1, 40);
            let first = s.m.i32(0);
            let data_words = s.op(
                b,
                "cbufferLoadLegacy.i32",
                Attr::ReadOnly,
                s.t.cbuf_ret,
                59,
                &[user, first],
            );
            let zero = s.m.extract(b, data_words, 1);
            let i32_result = s.m.i32(9);
            let table_row = s.m.bin(b, Bin::Add, i32_result, zero);
            s.op(
                b,
                "cbufferLoadLegacy.i32",
                Attr::ReadOnly,
                s.t.cbuf_ret,
                59,
                &[flat, table_row],
            );
        });
        assert_eq!(
            table_rows,
            [
                CbufferRow {
                    space: Some(0),
                    literal: Some(0),
                    feeds_a_row: true
                },
                CbufferRow {
                    space: Some(3),
                    literal: None,
                    feeds_a_row: false
                },
            ]
        );
    }

    #[test]
    fn a_heap_handle_has_no_binding_space() {
        let table_rows = rows_of(|s, b| {
            let index = s.m.i32(7);
            let no = s.m.bool(false);
            let operation_result = s.op(
                b,
                "createHandleFromHeap",
                Attr::ReadNone,
                s.t.handle,
                218,
                &[index, no, no],
            );
            let table_row = s.m.i32(2);
            s.op(
                b,
                "cbufferLoadLegacy.i32",
                Attr::ReadOnly,
                s.t.cbuf_ret,
                59,
                &[operation_result, table_row],
            );
        });
        assert_eq!(
            table_rows,
            [CbufferRow {
                space: None,
                literal: Some(2),
                feeds_a_row: false
            }]
        );
    }
}
