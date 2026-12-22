use std::iter;
pub fn put_u30(raw_bytes: &mut Vec<u8>, mut value: u32) {
    loop {
        let byte = (value & 0x7F) as u8;
        value >>= 7;
        if value == 0 {
            raw_bytes.push(byte);
            return;
        }
        raw_bytes.push(byte | 0x80);
    }
}

#[derive(Default)]
pub struct Code(pub Vec<u8>);

impl Code {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn op(mut self, opcode: u8) -> Self {
        self.0.push(opcode);
        self
    }

    fn op_u30(mut self, opcode: u8, value: u32) -> Self {
        self.0.push(opcode);
        put_u30(&mut self.0, value);
        self
    }

    fn op_u30_u30(mut self, opcode: u8, first: u32, second: u32) -> Self {
        self.0.push(opcode);
        put_u30(&mut self.0, first);
        put_u30(&mut self.0, second);
        self
    }

    #[must_use]
    pub fn getlocal(self, index: u8) -> Self {
        match index {
            0..=3 => self.op(0xD0 + index),
            _ => self.op_u30(0x62, u32::from(index)),
        }
    }
    #[must_use]
    pub fn setlocal(self, index: u8) -> Self {
        match index {
            0..=3 => self.op(0xD4 + index),
            _ => self.op_u30(0x63, u32::from(index)),
        }
    }
    #[must_use]
    pub fn pushscope(self) -> Self {
        self.op(0x30)
    }
    #[must_use]
    pub fn popscope(self) -> Self {
        self.op(0x1D)
    }
    #[must_use]
    pub fn pushnull(self) -> Self {
        self.op(0x20)
    }
    #[must_use]
    pub fn pushtrue(self) -> Self {
        self.op(0x26)
    }
    #[must_use]
    pub fn pushfalse(self) -> Self {
        self.op(0x27)
    }
    #[must_use]
    pub fn pushbyte(mut self, value: u8) -> Self {
        self.0.extend([0x24, value]);
        self
    }
    #[must_use]
    pub fn pushstring(self, string: u32) -> Self {
        self.op_u30(0x2C, string)
    }
    #[must_use]
    pub fn logical_not(self) -> Self {
        self.op(0x96)
    }
    #[must_use]
    pub fn bitand(self) -> Self {
        self.op(0xA8)
    }
    #[must_use]
    pub fn convert_b(self) -> Self {
        self.op(0x76)
    }
    #[must_use]
    pub fn strictequals(self) -> Self {
        self.op(0xAC)
    }
    #[must_use]
    pub fn returnvoid(self) -> Self {
        self.op(0x47)
    }
    #[must_use]
    pub fn constructsuper(self, arguments: u32) -> Self {
        self.op_u30(0x49, arguments)
    }
    #[must_use]
    pub fn construct(self, arguments: u32) -> Self {
        self.op_u30(0x42, arguments)
    }
    #[must_use]
    pub fn getlex(self, name: u32) -> Self {
        self.op_u30(0x60, name)
    }
    #[must_use]
    pub fn findpropstrict(self, name: u32) -> Self {
        self.op_u30(0x5D, name)
    }
    #[must_use]
    pub fn getproperty(self, name: u32) -> Self {
        self.op_u30(0x66, name)
    }
    #[must_use]
    pub fn setproperty(self, name: u32) -> Self {
        self.op_u30(0x61, name)
    }
    #[must_use]
    pub fn initproperty(self, name: u32) -> Self {
        self.op_u30(0x68, name)
    }
    #[must_use]
    pub fn callproperty(self, name: u32, arguments: u32) -> Self {
        self.op_u30_u30(0x46, name, arguments)
    }
    #[must_use]
    pub fn callpropvoid(self, name: u32, arguments: u32) -> Self {
        self.op_u30_u30(0x4F, name, arguments)
    }
    #[must_use]
    pub fn newclass(self, class: u32) -> Self {
        self.op_u30(0x58, class)
    }
}

struct Method {
    parameters: u32,
    max_stack: u32,
    locals: u32,
    init_scope: u32,
    code: Vec<u8>,
}

struct Class {
    name: u32,
    base: u32,
    ancestry: Vec<u32>,
    constructor: u32,
    class_init: u32,
    slots: Vec<u32>,
    methods: Vec<(u32, u32)>,
}

pub struct Body {
    pub parameters: u32,
    pub max_stack: u32,
    pub locals: u32,
    pub code: Code,
}

#[derive(Default)]
pub struct Abc {
    strings: Vec<Vec<u8>>,
    namespaces: Vec<u32>,
    multinames: Vec<(u32, u32)>,
    methods: Vec<Method>,
    classes: Vec<Class>,
}

fn index_of<T: PartialEq>(entries: &mut Vec<T>, record: T) -> u32 {
    let location = match entries.iter().position(|known| *known == record) {
        Some(location) => location,
        None => {
            entries.push(record);
            entries.len() - 1
        }
    };
    location as u32 + 1
}

impl Abc {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn string(&mut self, contents: &[u8]) -> u32 {
        index_of(&mut self.strings, contents.to_vec())
    }

    pub fn qname(&mut self, package: &[u8], name: &[u8]) -> u32 {
        let package = self.string(package);
        let name = self.string(name);
        let namespace = index_of(&mut self.namespaces, package);
        index_of(&mut self.multinames, (namespace, name))
    }

    pub fn class_name(&mut self, full: &[u8]) -> Option<u32> {
        let dot = full.iter().rposition(|&byte| byte == b'.')?;
        Some(self.qname(full.get(..dot)?, full.get(dot + 1..)?))
    }

    fn method(&mut self, content: Body, initial_scope: u32) -> u32 {
        self.methods.push(Method {
            parameters: content.parameters,
            max_stack: content.max_stack,
            locals: content.locals,
            init_scope: initial_scope,
            code: content.code.0,
        });
        self.methods.len() as u32 - 1
    }

    pub fn class(
        &mut self,
        name: u32,
        ancestry: &[u32],
        constructor: Body,
        slots: &[u32],
        methods: Vec<(u32, Body)>,
    ) -> Option<()> {
        let base = *ancestry.last()?;
        let depth = u32::try_from(ancestry.len()).ok()?;
        let class_initial = self.method(
            Body {
                parameters: 0,
                max_stack: 1,
                locals: 1,
                code: Code::new().getlocal(0).pushscope().returnvoid(),
            },
            depth + 2,
        );
        let constructor = self.method(constructor, depth + 3);
        let methods = methods
            .into_iter()
            .map(|(name, content)| (name, self.method(content, depth + 3)))
            .collect();
        self.classes.push(Class {
            name,
            base,
            ancestry: ancestry.to_vec(),
            constructor,
            class_init: class_initial,
            slots: slots.to_vec(),
            methods,
        });
        Some(())
    }

    #[must_use]
    pub fn do_abc(mut self) -> Option<Vec<u8>> {
        let mut scripts = Vec::with_capacity(self.classes.len());
        for index in 0..self.classes.len() {
            let class = &self.classes[index];
            let (name, base, ancestry) = (class.name, class.base, class.ancestry.clone());
            let mut code = Code::new().getlocal(0).pushscope().findpropstrict(name);
            for &ancestor in &ancestry {
                code = code.getlex(ancestor).pushscope();
            }
            code = code.getlex(base).newclass(u32::try_from(index).ok()?);
            for _ in &ancestry {
                code = code.popscope();
            }
            code = code.initproperty(name).returnvoid();
            let depth = u32::try_from(ancestry.len()).ok()?;
            let script = self.method(
                Body {
                    parameters: 0,
                    max_stack: 2,
                    locals: 1,
                    code,
                },
                1,
            );
            scripts.push((script, depth));
        }

        let mut abc = Vec::new();
        abc.extend(16u16.to_le_bytes());
        abc.extend(46u16.to_le_bytes());
        abc.extend([0, 0, 0]);
        put_u30(&mut abc, u32::try_from(self.strings.len() + 1).ok()?);
        for contents in &self.strings {
            put_u30(&mut abc, u32::try_from(contents.len()).ok()?);
            abc.extend(contents);
        }
        put_u30(&mut abc, u32::try_from(self.namespaces.len() + 1).ok()?);
        for &name in &self.namespaces {
            abc.push(0x16);
            put_u30(&mut abc, name);
        }
        abc.push(0);
        put_u30(&mut abc, u32::try_from(self.multinames.len() + 1).ok()?);
        for &(namespace, name) in &self.multinames {
            abc.push(0x07);
            put_u30(&mut abc, namespace);
            put_u30(&mut abc, name);
        }
        put_u30(&mut abc, u32::try_from(self.methods.len()).ok()?);
        for method in &self.methods {
            put_u30(&mut abc, method.parameters);
            abc.push(0);
            abc.extend(iter::repeat_n(0, method.parameters as usize));
            abc.extend([0, 0]);
        }
        abc.push(0);
        put_u30(&mut abc, u32::try_from(self.classes.len()).ok()?);
        for class in &self.classes {
            put_u30(&mut abc, class.name);
            put_u30(&mut abc, class.base);
            abc.push(0x01);
            abc.push(0);
            put_u30(&mut abc, class.constructor);
            put_u30(
                &mut abc,
                u32::try_from(class.slots.len() + class.methods.len()).ok()?,
            );
            for &slot in &class.slots {
                put_u30(&mut abc, slot);
                abc.extend([0, 0, 0, 0]);
            }
            for &(name, method) in &class.methods {
                put_u30(&mut abc, name);
                abc.extend([1, 0]);
                put_u30(&mut abc, method);
            }
        }
        for class in &self.classes {
            put_u30(&mut abc, class.class_init);
            abc.push(0);
        }
        put_u30(&mut abc, u32::try_from(self.classes.len()).ok()?);
        for (index, (class, &(script, _))) in self.classes.iter().zip(&scripts).enumerate() {
            put_u30(&mut abc, script);
            abc.push(1);
            put_u30(&mut abc, class.name);
            abc.extend([4, 1]);
            put_u30(&mut abc, u32::try_from(index).ok()?);
        }
        put_u30(&mut abc, u32::try_from(self.methods.len()).ok()?);
        let scope_of_script = |method: usize| {
            scripts
                .iter()
                .find(|&&(script, _)| script as usize == method)
        };
        for (index, method) in self.methods.iter().enumerate() {
            put_u30(&mut abc, u32::try_from(index).ok()?);
            put_u30(&mut abc, method.max_stack);
            put_u30(&mut abc, method.locals);
            put_u30(&mut abc, method.init_scope);
            let maximum_scope = match scope_of_script(index) {
                Some(&(_, depth)) => depth + 2,
                None => method.init_scope + 1,
            };
            put_u30(&mut abc, maximum_scope);
            put_u30(&mut abc, u32::try_from(method.code.len()).ok()?);
            abc.extend(&method.code);
            abc.extend([0, 0]);
        }
        let mut content = 1u32.to_le_bytes().to_vec();
        content.push(0);
        content.extend(abc);
        Some(content)
    }
}

pub const SPRITE_ASSET_ANCESTRY: [(&str, &str); 7] = [
    ("", "Object"),
    ("flash.events", "EventDispatcher"),
    ("flash.display", "DisplayObject"),
    ("flash.display", "InteractiveObject"),
    ("flash.display", "DisplayObjectContainer"),
    ("flash.display", "Sprite"),
    ("mx.core", "SpriteAsset"),
];

impl Abc {
    pub fn ancestry(&mut self, ancestry: &[(&str, &str)]) -> Vec<u32> {
        ancestry
            .iter()
            .map(|(package, name)| self.qname(package.as_bytes(), name.as_bytes()))
            .collect()
    }

    pub fn sprite_asset(&mut self, full: &[u8]) -> Option<u32> {
        let ancestry = self.ancestry(&SPRITE_ASSET_ANCESTRY);
        let name = self.class_name(full)?;
        let constructor = Body {
            parameters: 0,
            max_stack: 1,
            locals: 1,
            code: Code::new()
                .getlocal(0)
                .pushscope()
                .getlocal(0)
                .constructsuper(0)
                .returnvoid(),
        };
        self.class(name, &ancestry, constructor, &[], Vec::new())?;
        Some(name)
    }
}

#[cfg(test)]
mod tests {
    use super::{Abc, Body, Code, put_u30};

    #[test]
    fn u30_takes_seven_bits_a_byte_low_first() {
        let mut output = Vec::new();
        for value in [0, 0x7F, 0x80, 0x3FFF, 0x4000] {
            put_u30(&mut output, value);
        }
        assert_eq!(
            output,
            [0x00, 0x7F, 0x80, 0x01, 0xFF, 0x7F, 0x80, 0x80, 0x01]
        );
    }

    #[test]
    fn a_sprite_asset_class_is_compiled_as_the_titles_own_are() {
        let mut abc = Abc::new();
        abc.sprite_asset(b"platform_keys.input_icons.Main_Button_33")
            .unwrap();
        let content = abc.do_abc().unwrap();
        assert_eq!(&content[..9], &[1, 0, 0, 0, 0, 16, 0, 46, 0]);
        let location = |code: &[u8]| {
            content
                .windows(code.len())
                .position(|window| window == code)
        };
        assert!(location(&[1, 1, 9, 10, 3, 0xD0, 0x30, 0x47]).is_some());
        assert!(location(&[1, 1, 10, 11, 6, 0xD0, 0x30, 0xD0, 0x49, 0x00, 0x47]).is_some());
        let script = location(&[2, 1, 1, 9]).unwrap();
        let code = &content[script + 5..];
        assert!(code.iter().filter(|&&operation| operation == 0x30).count() >= 8);
        assert!(location(&[0x1D; 7]).is_some());
    }

    #[test]
    fn code_takes_the_short_form_of_a_local_and_u30_operands() {
        let code = Code::new()
            .getlocal(3)
            .getlocal(4)
            .setlocal(1)
            .setlocal(200)
            .pushbyte(0xFF)
            .callproperty(0x80, 2);

        assert_eq!(
            code.0,
            [
                0xD3, 0x62, 0x04, 0xD5, 0x63, 0xC8, 0x01, 0x24, 0xFF, 0x46, 0x80, 0x01, 0x02
            ]
        );
    }

    #[test]
    fn a_name_is_pooled_once_and_a_class_name_splits_at_its_last_dot() {
        let mut abc = Abc::new();

        let name = abc.qname(b"a.b", b"C");

        assert_eq!(abc.string(b"a.b"), 1);
        assert_eq!(abc.string(b"C"), 2);
        assert_eq!(abc.class_name(b"a.b.C"), Some(name));
        assert_eq!(abc.qname(b"a.b", b"D"), name + 1);
        assert_eq!(abc.class_name(b"C"), None);
        let content = || Body {
            parameters: 0,
            max_stack: 0,
            locals: 1,
            code: Code::new().returnvoid(),
        };
        assert_eq!(abc.class(name, &[], content(), &[], Vec::new()), None);
        assert_eq!(
            abc.class(name, &[name + 1], content(), &[], Vec::new()),
            Some(())
        );
    }

    #[test]
    fn a_class_with_a_slot_and_a_method_is_written_whole() {
        let mut abc = Abc::new();
        let name = abc.qname(b"p", b"C");
        let base = abc.qname(b"", b"Object");
        let slot = abc.qname(b"", b"s");
        let method = abc.qname(b"", b"m");
        let content = |parameters, maximum_stack, locals| Body {
            parameters,
            max_stack: maximum_stack,
            locals,
            code: Code::new().returnvoid(),
        };
        let methods = vec![(method, content(2, 1, 3))];
        abc.class(name, &[base], content(1, 2, 2), &[slot], methods)
            .unwrap();

        let stored = abc.do_abc().unwrap();

        let expected: [&[u8]; 14] = [
            &[1, 0, 0, 0, 0, 16, 0, 46, 0, 0, 0, 0],
            b"\x07\x01p\x01C\x00\x06Object\x01s\x01m",
            &[3, 0x16, 1, 0x16, 3, 0],
            &[5, 7, 1, 2, 7, 2, 4, 7, 2, 5, 7, 2, 6],
            &[4, 0, 0, 0, 0, 1, 0, 0, 0, 0, 2, 0, 0, 0, 0, 0],
            &[0, 0, 0, 0, 0],
            &[1, 1, 2, 0x01, 0, 1, 2, 3, 0, 0, 0, 0, 4, 1, 0, 2, 0, 0],
            &[1, 3, 1, 1, 4, 1, 0],
            &[4, 0, 1, 1, 3, 4, 3, 0xD0, 0x30, 0x47, 0, 0],
            &[1, 2, 2, 4, 5, 1, 0x47, 0, 0],
            &[2, 1, 3, 4, 5, 1, 0x47, 0, 0],
            &[3, 2, 1, 1, 3, 15],
            &[0xD0, 0x30, 0x5D, 1, 0x60, 2, 0x30, 0x60, 2],
            &[0x58, 0, 0x1D, 0x68, 1, 0x47, 0, 0],
        ];
        assert_eq!(stored, expected.concat());
    }
}
