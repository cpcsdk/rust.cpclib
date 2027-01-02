//! Types, declarators, and the attributes that go with them

use super::*;

impl Parser<'_> {
    pub(super) fn starts_type(&self, token: &Token) -> bool {
        if token.kind != Kind::Ident {
            return false;
        }
        matches!(
            &*token.text,
            "void"
                | "char"
                | "short"
                | "int"
                | "long"
                | "signed"
                | "unsigned"
                | "_Bool"
                | "struct"
                | "union"
                | "enum"
                | "const"
                | "constexpr"
                | "volatile"
                | "restrict"
                | "typedef"
                | "extern"
                | "static"
                | "register"
                | "auto"
                | "inline"
                | "__firmware"
                | "__bare"
                | "__compile_time"
                | "__interrupt"
                | "__bank"
                | "__align"
        ) || UNSUPPORTED_TYPES.contains(&&*token.text)
            || match self.lookup(&token.text) {
                Some(entity) => matches!(entity, Entity::Typedef(_)),
                None => token.is("bool")
            }
    }

    pub(super) fn specifiers(&mut self) -> Result<(Specifiers, Type)> {
        let start = self.loc();
        let mut specifiers = Specifiers::default();
        let mut ty: Option<Type> = None;
        let mut signed: Option<bool> = None;
        // int, short and char
        let (mut int, mut short, mut char, mut long) = (false, false, false, false);
        let (mut volatile, mut constant) = (false, false);
        while !self.at_end() && self.starts_type(&self.peek().clone()) {
            let token = self.peek().clone();
            let is_base = signed.is_some() || int || short || char || ty.is_some();
            match &*token.text {
                "restrict" | "register" | "auto" => {},
                "const" => constant = true,
                "constexpr" => specifiers.constexpr = Some(token.loc),
                "volatile" => volatile = true,
                "inline" => specifiers.attributes.inline = true,
                "typedef" => specifiers.typedef = true,
                "extern" => specifiers.is_extern = true,
                "static" => specifiers.is_static = true,
                "__firmware" => specifiers.attributes.firmware = true,
                "__bare" => specifiers.attributes.bare = true,
                "__compile_time" => specifiers.attributes.compile_time = true,
                "__interrupt" => specifiers.attributes.interrupt = true,
                "__bank" | "__align" => {
                    self.pos += 1;
                    self.placement(&token, &mut specifiers.attributes)?;
                    continue;
                },
                "signed" => signed = Some(true),
                "unsigned" => signed = Some(false),
                "int" => int = true,
                "short" => short = true,
                "char" => char = true,
                "long" if long => {
                    return self.error("`long long` is not supported: 32 bits is the maximum");
                },
                "long" => long = true,
                name if UNSUPPORTED_TYPES.contains(&name) => {
                    return self.error("floating-point types are not supported");
                },
                "void" if !is_base => ty = Some(Type::Void),
                "_Bool" if !is_base => ty = Some(Type::Bool),
                "bool" if !is_base && self.lookup("bool").is_none() => ty = Some(Type::Bool),
                "struct" | "union" if !is_base => {
                    self.pos += 1;
                    ty = Some(self.struct_type(&token)?);
                    continue;
                },
                "enum" if !is_base => {
                    self.pos += 1;
                    self.enum_type(&token)?;
                    ty = Some(INT);
                    continue;
                },
                name => {
                    if is_base {
                        // `T T;` declares a variable named as a type, and older programs have
                        // their own `typedef unsigned char bool;`
                        let known = self.lookup(name);
                        if matches!(known, Some(Entity::Typedef(_)))
                            || (name == "bool" && known.is_none())
                        {
                            break;
                        }
                        return self.error("there is already a type before");
                    }
                    let Some(Entity::Typedef(named)) = self.lookup(name)
                    else {
                        unreachable!("starts_type has checked it");
                    };
                    ty = Some(named.clone());
                }
            }
            self.pos += 1;
        }
        let arithmetic = signed.is_some() || int || short || char || long;
        let ty = match ty {
            Some(_) if arithmetic => {
                return self.error_at(start, "these types cannot be combined");
            },
            Some(ty) => ty,
            None if !arithmetic => {
                return self.error(format!("a type is expected, not `{}`", self.peek().text));
            },
            None if (char && (int || short)) || (long && (char || short)) => {
                return self.error_at(start, "these types cannot be combined");
            },
            None => {
                Type::Int {
                    bytes: match (char, long) {
                        (true, _) => 1,
                        (_, true) => 4,
                        _ => 2
                    },
                    signed: signed.unwrap_or(!char)
                }
            },
        };
        if let Some(loc) = specifiers.constexpr {
            if specifiers.typedef || specifiers.is_extern || volatile {
                return self.error_at(
                    loc,
                    "`constexpr` does not go with `typedef`, `extern` or `volatile`"
                );
            }
            specifiers.is_static = true;
        }
        let ty = if volatile { ty.volatile() } else { ty };
        Ok((specifiers, if constant { ty.constant() } else { ty }))
    }

    fn struct_type(&mut self, keyword: &Token) -> Result<Type> {
        let is_union = keyword.is("union");
        let name = if self.peek().kind == Kind::Ident && !self.is("{") {
            Some(self.ident()?)
        }
        else {
            None
        };
        let defines = self.is("{");
        let known = name.as_ref().and_then(|n| {
            if defines {
                self.scopes.last().unwrap().tags.get(&n.text)
            }
            else {
                self.lookup_tag(&n.text)
            }
        });
        let id = match known {
            Some(Tag::Struct(id)) if self.front.structs.0[*id].is_union == is_union => *id,
            Some(_) => {
                return self.error_at(
                    name.unwrap().loc,
                    "this name is already the one of another kind of type"
                );
            },
            None => {
                let id = self.front.structs.0.len();
                self.front.structs.0.push(Struct {
                    name: name
                        .as_ref()
                        .map_or("(anonymous)".into(), |n| n.text.clone()),
                    is_union,
                    members: None,
                    size: 0
                });
                if let Some(name) = &name {
                    self.scope().tags.insert(name.text.clone(), Tag::Struct(id));
                }
                id
            }
        };
        if !defines {
            if name.is_none() {
                return self.error("a name or `{` is expected");
            }
            return Ok(Type::Struct(id));
        }
        if self.front.structs.0[id].members.is_some() {
            return self.error("this type is already defined");
        }
        self.expect("{")?;
        let mut members: Vec<Member> = Vec::new();
        let mut offset: u32 = 0;
        let mut size: u32 = 0;
        while !self.take("}") {
            let (specifiers, base) = self.specifiers()?;
            self.no_specifier(&specifiers)?;
            loop {
                let (member_name, ty, loc) = if self.is(";") {
                    // only the anonymous structs can have no name
                    if !matches!(base.plain(), Type::Struct(_)) {
                        return self.error("a name is expected");
                    }
                    ("".into(), base.clone(), self.loc())
                }
                else {
                    let (name, ty, attributes) = self.declarator(base.clone())?;
                    self.no_attribute(&attributes)?;
                    let Some(name) = name
                    else {
                        return self.error("a name is expected");
                    };
                    (name.text.clone(), ty, name.loc)
                };
                if self.is(":") {
                    return self.error("bit-fields are not supported");
                }
                if !member_name.is_empty() && members.iter().any(|m| m.name == member_name) {
                    return self.error_at(loc, format!("`{member_name}` already exists"));
                }
                let member_size = self.size_of(&ty, loc)? as u32;
                members.push(Member {
                    name: member_name,
                    ty,
                    offset: offset as u16
                });
                size = size.max(offset + member_size);
                if !is_union {
                    offset += member_size;
                }
                if size > 0xFFFF {
                    return self.error_at(loc, "this type does not fit in the memory");
                }
                if !self.take(",") {
                    break;
                }
            }
            self.expect(";")?;
        }
        let definition = &mut self.front.structs.0[id];
        definition.members = Some(members);
        definition.size = size as u16;
        Ok(Type::Struct(id))
    }

    fn enum_type(&mut self, _keyword: &Token) -> Result<()> {
        let name = if self.peek().kind == Kind::Ident && !self.is("{") {
            Some(self.ident()?)
        }
        else {
            None
        };
        if !self.take("{") {
            let Some(name) = name
            else {
                return self.error("a name or `{` is expected");
            };
            return match self.lookup_tag(&name.text) {
                Some(Tag::Enum) => Ok(()),
                _ => self.error_at(name.loc, format!("`enum {}` is not known", name.text))
            };
        }
        if let Some(name) = name {
            self.scope().tags.insert(name.text, Tag::Enum);
        }
        let mut value = 0;
        while !self.take("}") {
            let name = self.ident()?;
            if self.take("=") {
                value = self.constant_expression()?;
            }
            if !(-0x8000..=0xFFFF).contains(&value) {
                return self.error_at(name.loc, "an `enum` has 16 bits: 65535 is the maximum");
            }
            self.bind(&name, Entity::Constant(value))?;
            value += 1;
            if !self.take(",") {
                self.expect("}")?;
                break;
            }
        }
        Ok(())
    }

    /// The name that is declared, its type, and the attributes that follow
    pub(super) fn declarator(&mut self, base: Type) -> Result<(Option<Token>, Type, Attributes)> {
        let mut ty = base;
        loop {
            if self.take("*") {
                ty = ty.ptr();
            }
            else if self.take("volatile") {
                ty = ty.volatile();
            }
            else if self.take("const") {
                ty = ty.constant();
            }
            else if !self.take("restrict") {
                break;
            }
        }
        // `(*name)(...)`: what is inside applies to what follows
        let nested = self.is("(") && {
            let next = self.peek_at(1);
            next.is("*") || next.is("(") || (next.kind == Kind::Ident && !self.starts_type(next))
        };
        if nested {
            let inside = self.pos + 1;
            self.skip_parentheses()?;
            let (mut ty, mut attributes) = self.declarator_suffix(ty)?;
            // `void (*vector)(void) __at(0x39)`: this is the place of the pointer
            if let Type::Func(func) = &ty {
                let mut func = (**func).clone();
                attributes.at = func.attributes.at.take();
                attributes.bank = func.attributes.bank.take();
                attributes.align = func.attributes.align.take();
                ty = Type::Func(Rc::new(func));
            }
            let after = self.pos;
            self.pos = inside;
            let (name, ty, inner) = self.nested(|parser| parser.declarator(ty))?;
            self.expect(")")?;
            self.pos = after;
            attributes.add(&inner);
            if let Type::Func(func) = ty {
                // it was only a function between parentheses
                let mut func = (*func).clone();
                func.attributes.add(&attributes);
                return Ok((name, Type::Func(Rc::new(func)), Attributes::default()));
            }
            return Ok((name, ty, attributes));
        }
        let name = if !self.at_end()
            && self.peek().kind == Kind::Ident
            && !is_keyword(&self.peek().text)
        {
            Some(self.next())
        }
        else {
            None
        };
        let (ty, attributes) = self.declarator_suffix(ty)?;
        Ok((name, ty, attributes))
    }

    fn skip_parentheses(&mut self) -> Result<()> {
        let start = self.loc();
        let mut depth = 0;
        loop {
            if self.at_end() {
                return self.error_at(start, "this parenthesis is never closed");
            }
            let token = self.next();
            if token.is("(") {
                depth += 1;
            }
            else if token.is(")") {
                depth -= 1;
                if depth == 0 {
                    return Ok(());
                }
            }
        }
    }

    fn declarator_suffix(&mut self, ty: Type) -> Result<(Type, Attributes)> {
        let loc = self.loc();
        if self.take("[") {
            let len = if self.is("]") {
                None
            }
            else {
                let loc = self.loc();
                let value = self.constant_expression()?;
                match u16::try_from(value) {
                    Ok(len) if len > 0 => Some(len),
                    _ => return self.error_at(loc, "this is not the size of an array")
                }
            };
            self.expect("]")?;
            let (of, attributes) = self.declarator_suffix(ty)?;
            if matches!(of.plain(), Type::Func(_) | Type::Void) {
                return self.error_at(loc, format!("no array of `{}` can exist", self.show(&of)));
            }
            return Ok((Type::Array(Rc::new(of), len), attributes));
        }
        if self.is("(") {
            self.pos += 1;
            let params = self.parameters()?;
            if matches!(ty, Type::Array(..) | Type::Func(_)) {
                return self.error_at(loc, "a function cannot return this");
            }
            let ty = ty.plain().clone();
            if matches!(ty.plain(), Type::Struct(_)) {
                return self.error_at(
                    loc,
                    "a function cannot return a struct yet: give it a pointer to fill"
                );
            }
            let attributes = self.attributes()?;
            self.check_registers(&params, &attributes, &ty, loc)?;
            let func = FuncType {
                ret: ty,
                params,
                attributes
            };
            return Ok((Type::Func(Rc::new(func)), Attributes::default()));
        }
        let attributes = self.attributes()?;
        Ok((ty, attributes))
    }

    fn check_registers(
        &self,
        params: &[ParamType],
        attributes: &Attributes,
        ret: &Type,
        loc: Loc
    ) -> Result<()> {
        for (i, param) in params.iter().enumerate() {
            let Some(reg) = param.reg
            else {
                continue;
            };
            if reg.width() != param.ty.width() {
                return self.error_at(
                    loc,
                    format!(
                        "`{}` does not have the size of the register `{}`",
                        self.show(&param.ty),
                        reg.name()
                    )
                );
            }
            if params[..i]
                .iter()
                .any(|p| p.reg.is_some_and(|r| r.overlaps(reg)))
            {
                return self.error_at(
                    loc,
                    format!("the register `{}` is used by two arguments", reg.name())
                );
            }
        }
        match attributes.returns {
            Some(_) if *ret == Type::Void => {
                self.error_at(loc, "`void` cannot be returned in a register")
            },
            Some(RetLoc::Reg(reg)) if reg.width() != ret.width() => {
                self.error_at(
                    loc,
                    format!(
                        "`{}` does not have the size of the register `{}`",
                        self.show(ret),
                        reg.name()
                    )
                )
            },
            Some(RetLoc::Carry | RetLoc::Zero) if ret.width() != Width::B => {
                self.error_at(loc, "a flag is returned as a `_Bool` or a `char`")
            },
            _ => Ok(())
        }
    }

    fn parameters(&mut self) -> Result<Vec<ParamType>> {
        let mut params = Vec::new();
        if self.take(")") {
            return Ok(params);
        }
        if self.is("void") && self.peek_at(1).is(")") {
            self.pos += 2;
            return Ok(params);
        }
        loop {
            if self.is("...") {
                return self.error("variadic functions are not supported");
            }
            let loc = self.loc();
            let (specifiers, base) = self.specifiers()?;
            self.no_specifier(&specifiers)?;
            let (name, ty, attributes) = self.declarator(base)?;
            self.no_attribute(&attributes)?;
            let ty = match ty {
                Type::Array(of, _) => Type::Ptr(of),
                Type::Func(_) => ty.ptr(),
                ref ty if matches!(ty.plain(), Type::Struct(_)) => {
                    return self
                        .error_at(loc, "a struct cannot be an argument yet: give its address");
                },
                ref ty if *ty == Type::Void => {
                    return self.error_at(loc, "an argument cannot be `void`");
                },
                ty => ty
            };
            let mut reg = None;
            if self.take("__reg") {
                self.expect("(")?;
                reg = Some(self.register()?);
                self.expect(")")?;
            }
            params.push(ParamType {
                name: name.map(|n| n.text),
                ty,
                reg
            });
            if self.take(")") {
                return Ok(params);
            }
            self.expect(",")?;
        }
    }

    pub(super) fn register(&mut self) -> Result<Reg> {
        match Reg::parse(&self.peek().text) {
            Some(reg) => {
                self.pos += 1;
                Ok(reg)
            },
            None => self.error(format!("`{}` is not a register", self.peek().text))
        }
    }

    pub(super) fn attributes(&mut self) -> Result<Attributes> {
        let mut attributes = Attributes::default();
        loop {
            let token = self.peek().clone();
            if self.at_end() || token.kind != Kind::Ident {
                return Ok(attributes);
            }
            match &*token.text {
                "__firmware" => {
                    self.pos += 1;
                    attributes.firmware = true;
                },
                "__bare" => {
                    self.pos += 1;
                    attributes.bare = true;
                },
                "__compile_time" => {
                    self.pos += 1;
                    attributes.compile_time = true;
                },
                "__interrupt" => {
                    self.pos += 1;
                    attributes.interrupt = true;
                },
                "__bank" | "__align" => {
                    self.pos += 1;
                    self.placement(&token, &mut attributes)?;
                },
                "__at" | "__nops" => {
                    self.pos += 1;
                    self.expect("(")?;
                    let value = self.constant_expression()?;
                    self.expect(")")?;
                    if &*token.text == "__at" {
                        attributes.at = Some(value as u16);
                    }
                    else {
                        attributes.nops = Some(value as u32);
                    }
                },
                "__returns" => {
                    self.pos += 1;
                    self.expect("(")?;
                    attributes.returns = Some(if self.take("carry") {
                        RetLoc::Carry
                    }
                    else if self.take("zero") {
                        RetLoc::Zero
                    }
                    else {
                        RetLoc::Reg(self.register()?)
                    });
                    self.expect(")")?;
                },
                "__clobbers" => {
                    self.pos += 1;
                    self.expect("(")?;
                    while !self.take(")") {
                        let name = self.next();
                        if Reg::parse(&name.text).is_none() && !matches!(&*name.text, "f" | "af") {
                            return self
                                .error_at(name.loc, format!("`{}` is not a register", name.text));
                        }
                        attributes.clobbers.push(name.text);
                        if !self.take(",") {
                            self.expect(")")?;
                            break;
                        }
                    }
                },
                _ => return Ok(attributes)
            }
        }
    }

    /// The same for what comes before the type
    fn no_specifier(&self, specifiers: &Specifiers) -> Result<()> {
        if let Some(loc) = specifiers.constexpr {
            return self.error_at(loc, "`constexpr` is for a variable or a function");
        }
        self.no_attribute(&specifiers.attributes)
    }

    /// Where an attribute would not change anything
    pub(super) fn no_attribute(&self, attributes: &Attributes) -> Result<()> {
        if *attributes != Attributes::default() {
            return self.error("an attribute is for a variable or a function: it cannot be here");
        }
        Ok(())
    }

    /// What follows `__bank` or `__align`
    fn placement(&mut self, token: &Token, attributes: &mut Attributes) -> Result<()> {
        self.expect("(")?;
        let loc = self.loc();
        let value = self.constant_expression()?;
        self.expect(")")?;
        if token.is("__align") {
            match u16::try_from(value) {
                Ok(value) if value.is_power_of_two() && value <= 0x4000 => {
                    attributes.align = Some(value);
                },
                _ => return self.error_at(loc, "a power of two is expected, up to 0x4000")
            }
        }
        else {
            match u8::try_from(value) {
                // the one of the Gate Array that puts a bank in 0x4000-0x7FFF
                Ok(value) if value & 0xC4 == 0xC4 => attributes.bank = Some(value),
                _ => {
                    return self.error_at(
                        loc,
                        "a bank is expected: 0xC4, 0xC5, 0xC6 or 0xC7, and 0xCC to 0xFF for the \
                         memory expansions"
                    );
                }
            }
        }
        Ok(())
    }

    pub(super) fn type_name(&mut self) -> Result<Type> {
        let (specifiers, base) = self.specifiers()?;
        self.no_specifier(&specifiers)?;
        let (name, ty, attributes) = self.declarator(base)?;
        self.no_attribute(&attributes)?;
        if let Some(name) = name {
            return self.error_at(name.loc, "only a type is expected");
        }
        Ok(ty)
    }
}
