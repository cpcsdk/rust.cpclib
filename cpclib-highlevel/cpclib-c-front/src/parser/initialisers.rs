//! What a variable contains at first

use super::*;

impl Parser<'_> {
    pub(super) fn constant_initialiser(&mut self, ty: Type) -> Result<(Type, Vec<Cell>)> {
        let loc = self.loc();
        let mut elements = Vec::new();
        let ty = self.constant_context(|parser| parser.initialiser(ty, &mut elements))?;
        let size = self.size_of(&ty, loc)?;
        let mut cells = vec![Cell::Byte(0); size as usize];
        for (offset, value) in elements {
            let value = self.evaluated(value, loc)?;
            if !place(&mut cells, offset, &value) {
                return self.error_at(loc, "the value of a global variable must be constant");
            }
        }
        Ok((ty, cells))
    }

    /// Gives the complete type, and what goes at each offset
    pub(super) fn initialiser(&mut self, ty: Type, out: &mut Vec<(u16, Expr)>) -> Result<Type> {
        self.designators = false;
        match ty {
            Type::Array(of, None) => {
                let len = self.array_initialiser(&of, None, 0, out)?;
                Ok(Type::Array(of, Some(len)))
            },
            ty => {
                self.initialise(&ty, 0, out)?;
                Ok(ty)
            }
        }
    }

    fn initialise(&mut self, ty: &Type, offset: u16, out: &mut Vec<(u16, Expr)>) -> Result<()> {
        if self.designators && self.is("{") {
            // nothing remains of what this place had before
            let end = offset as usize + self.size_of(ty, self.loc())? as usize;
            out.retain(|(at, _)| !(offset as usize..end).contains(&(*at as usize)));
        }
        match ty.plain() {
            Type::Array(of, len) => {
                self.array_initialiser(of, *len, offset, out)?;
                Ok(())
            },
            Type::Struct(id) => self.struct_initialiser(*id, offset, out),
            _ => {
                let braces = self.take("{");
                let loc = self.loc();
                let value = self.assignment()?;
                let value = self.convert(value, ty, loc)?;
                if braces {
                    self.take(",");
                    self.expect("}")?;
                }
                out.push((offset, value));
                Ok(())
            }
        }
    }

    fn array_initialiser(
        &mut self,
        of: &Type,
        len: Option<u16>,
        offset: u16,
        out: &mut Vec<(u16, Expr)>
    ) -> Result<u16> {
        let is_string = |t: &Token| t.kind == Kind::Str;
        if matches!(of.plain(), Type::Int { bytes: 1, .. })
            && (is_string(self.peek()) || (self.is("{") && is_string(self.peek_at(1))))
        {
            let braces = self.take("{");
            let loc = self.loc();
            let mut bytes = self.string()?;
            if braces {
                self.take(",");
                self.expect("}")?;
            }
            // the final 0 is dropped when there is exactly no room for it
            if len != Some(bytes.len() as u16) {
                bytes.push(0);
            }
            if len.is_some_and(|len| bytes.len() > len as usize) {
                return self.error_at(loc, "this string is too long for the array");
            }
            for (i, byte) in bytes.iter().enumerate() {
                out.push((offset + i as u16, constant(Width::B, *byte as i64)));
            }
            return Ok(len.unwrap_or(bytes.len() as u16));
        }

        let size = self.size_of(of, self.loc())?;
        let braces = self.take("{");
        if !braces && len.is_none() {
            return self.error("`{` is expected");
        }
        let mut index: u16 = 0;
        let mut max: u16 = 0;
        let mut inside = false;
        loop {
            if braces && self.take("}") {
                break;
            }
            if !braces && (Some(index) == len || self.is("}")) {
                break;
            }
            self.check_designated(inside, "[")?;
            let mut designated = false;
            if braces && self.take("[") {
                let loc = self.loc();
                let value = self.constant_expression()?;
                index = match u16::try_from(value) {
                    Ok(i) => i,
                    Err(_) => return self.error_at(loc, "this is not an index")
                };
                self.expect("]")?;
                designated = true;
            }
            if len.is_some_and(|len| index >= len) {
                return self.error("there are more values than the array can hold");
            }
            let Some(at) = size.checked_mul(index).and_then(|n| n.checked_add(offset))
            else {
                return self.error("this array does not fit in the memory");
            };
            inside = designated && !self.is("=");
            if designated {
                let (of, at) = self.designators(of.clone(), at)?;
                self.initialise(&of, at, out)?;
            }
            else {
                self.initialise(of, at, out)?;
            }
            let Some(next) = index.checked_add(1)
            else {
                return self.error("this array does not fit in the memory");
            };
            index = next;
            max = max.max(index);
            if !braces && Some(index) == len {
                break;
            }
            if !self.take(",") {
                if braces {
                    self.expect("}")?;
                }
                break;
            }
        }
        if len.is_none() && max == 0 {
            return self.error("the size of this array is not known");
        }
        Ok(len.unwrap_or(max))
    }

    fn struct_initialiser(
        &mut self,
        id: usize,
        offset: u16,
        out: &mut Vec<(u16, Expr)>
    ) -> Result<()> {
        let loc = self.loc();
        self.size_of(&Type::Struct(id), loc)?;
        let members = self.front.structs.0[id].members.clone().unwrap();
        let is_union = self.front.structs.0[id].is_union;
        let count = if is_union { 1 } else { members.len() };
        let braces = self.take("{");
        let mut index = 0;
        let mut inside = false;
        loop {
            if braces && self.take("}") {
                break;
            }
            if !braces && (index == count || self.is("}")) {
                break;
            }
            self.check_designated(inside, ".")?;
            let mut designated = None;
            if braces && self.take(".") {
                let name = self.ident()?;
                let Some(found) = self.front.structs.member(id, &name.text)
                else {
                    return self.error_at(name.loc, format!("no member is named `{}`", name.text));
                };
                let direct = members.iter().position(|m| m.name == name.text);
                // or it is the one of an anonymous member
                inside = direct.is_none() || !self.is("=");
                index = direct.unwrap_or(index);
                designated = Some(self.designators(found.0, found.1)?);
            }
            let (ty, at) = match designated {
                Some(found) => found,
                None => {
                    match members.get(index).filter(|_| index < count) {
                        Some(member) => (member.ty.clone(), member.offset),
                        None => return self.error("there are more values than members")
                    }
                },
            };
            self.initialise(&ty, offset + at, out)?;
            index += 1;
            if !braces && index == count {
                break;
            }
            if !self.take(",") {
                if braces {
                    self.expect("}")?;
                }
                break;
            }
        }
        Ok(())
    }

    /// What follows the first designator: `.size.x = `, `[2].y = `
    pub(super) fn designators(&mut self, mut ty: Type, mut at: u16) -> Result<(Type, u16)> {
        self.designators = true;
        loop {
            let loc = self.loc();
            if self.take(".") {
                let name = self.ident()?;
                let found = match ty.plain() {
                    Type::Struct(id) => self.front.structs.member(*id, &name.text),
                    _ => None
                };
                let Some((member, offset)) = found
                else {
                    return self.error_at(name.loc, format!("no member is named `{}`", name.text));
                };
                (ty, at) = (member, at + offset);
            }
            else if self.take("[") {
                let index = self.constant_expression()?;
                self.expect("]")?;
                let Type::Array(of, Some(len)) = ty.plain()
                else {
                    return self.error_at(loc, format!("`{}` is not an array", self.show(&ty)));
                };
                let index = u16::try_from(index).ok().filter(|i| i < len);
                let Some(index) = index
                else {
                    return self.error_at(loc, "this is not an index of this array");
                };
                at += self.size_of(of, loc)? * index;
                ty = (**of).clone();
            }
            else {
                self.expect("=")?;
                return Ok((ty, at));
            }
        }
    }

    /// C goes on from where `.size.x = 1` was, inside `size`: this has to be written
    fn check_designated(&self, inside: bool, designator: &str) -> Result<()> {
        if inside && !self.is(designator) && !self.is("}") {
            return self
                .error("a designator is expected, as the previous one went inside a member");
        }
        Ok(())
    }

    /// Adjacent string literals
    pub(super) fn string(&mut self) -> Result<Vec<u8>> {
        let mut bytes = Vec::new();
        while !self.at_end() && self.peek().kind == Kind::Str {
            bytes.extend(decode_string(&self.next())?);
        }
        Ok(bytes)
    }
}

/// Write a constant in an initialised variable
pub(super) fn place(cells: &mut [Cell], offset: u16, value: &Expr) -> bool {
    let i = offset as usize;
    // no half of an address stays when something else is written over the other one
    let end = (i + value.width.bytes() as usize).min(cells.len());
    if cells[i] == Cell::AddrHigh {
        cells[i - 1] = Cell::Byte(0);
    }
    if cells.get(end) == Some(&Cell::AddrHigh) {
        cells[end] = Cell::Byte(0);
    }
    match (&value.kind, value.width) {
        (ExprKind::Const(v), width) => {
            for (at, byte) in v.to_le_bytes()[..width.bytes() as usize].iter().enumerate() {
                cells[i + at] = Cell::Byte(*byte);
            }
        },
        (ExprKind::Addr(sym, at), _) => {
            cells[i] = Cell::Addr(sym.clone(), *at);
            cells[i + 1] = Cell::AddrHigh;
        },
        _ => return false
    }
    true
}
