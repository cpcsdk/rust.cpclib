//! The statements of a function

use super::*;

impl Parser<'_> {
    /// Up to the `}`
    pub(super) fn block_items(&mut self) -> Result<()> {
        while !self.take("}") {
            if self.at_end() {
                return self.error("`}` is missing at the end of the file");
            }
            // `name:` is a label even when the name is a type
            let is_declaration = self.starts_type(&self.peek().clone()) && !self.peek_at(1).is(":");
            if is_declaration {
                self.local_declarations()?;
            }
            else if !self.static_assert()? {
                self.statement()?;
            }
        }
        Ok(())
    }

    fn local_declarations(&mut self) -> Result<()> {
        let loc = self.loc();
        self.emit(Stmt::Line(loc));
        let (specifiers, base) = self.specifiers()?;
        if self.take(";") {
            return Ok(());
        }
        loop {
            let loc = self.loc();
            let (name, ty, attributes) = self.declarator(base.clone())?;
            let Some(name) = name
            else {
                return self.error_at(loc, "a name is expected");
            };
            self.declaration(&name, ty, &specifiers, attributes)?;
            if !self.take(",") {
                self.expect(";")?;
                return Ok(());
            }
        }
    }

    pub(super) fn condition(&mut self) -> Result<Expr> {
        self.expect("(")?;
        let value = self.condition_value()?;
        self.expect(")")?;
        Ok(value)
    }

    fn condition_value(&mut self) -> Result<Expr> {
        let loc = self.loc();
        let value = self.expression()?;
        self.truth_of(value, loc)
    }

    pub(super) fn truth_of(&mut self, value: Value, loc: Loc) -> Result<Expr> {
        let value = self.rvalue(value, loc)?;
        if !value.ty.is_scalar() {
            return self.error_at(
                loc,
                format!("`{}` is not a condition", self.show(&value.ty))
            );
        }
        Ok(truth(value.expr))
    }

    /// The body of a loop or of a condition, with its own scope
    fn sub_statement(&mut self) -> Result<()> {
        self.scopes.push(Scope::default());
        self.statement()?;
        self.scopes.pop();
        Ok(())
    }

    fn loop_body(&mut self, break_to: Label, continue_to: Label) -> Result<()> {
        let outside = self.cur().block;
        if let Some(timer) = self.cur().turn.take() {
            self.emit(Stmt::Timer(timer));
            self.enter(BlockKind::Exact);
        }
        let block = self.cur().block;
        self.cur().loops.push(Loop {
            break_to,
            continue_to: Some(continue_to),
            block
        });
        self.sub_statement()?;
        self.cur().loops.pop();
        self.cur().block = outside;
        Ok(())
    }

    fn enter(&mut self, kind: BlockKind) {
        let current = self.cur();
        current.blocks.push(kind);
        current.block = current.blocks.len();
    }

    /// Why a jump cannot go from a block to another
    fn bad_jump(&mut self, from: usize, to: usize) -> &'static str {
        let blocks = &self.cur().blocks;
        // the numbers are in the order of the source, so the biggest is the deepest
        match blocks[from.max(to) - 1] {
            BlockKind::Exact if from > to => {
                "this leaves an `__exact` block, whose duration would not be the one given"
            },
            BlockKind::Exact => "this enters an `__exact` block after its beginning",
            BlockKind::Bare if from > to => {
                "this leaves a `__bare_metal` block without giving the machine back"
            },
            BlockKind::Bare => "this enters a `__bare_metal` block without taking the machine"
        }
    }

    /// The `(n)` of `__exact` and `__wait`
    fn duration(&mut self) -> Result<u32> {
        self.expect("(")?;
        let loc = self.loc();
        let nops = self.constant_expression()?;
        self.expect(")")?;
        // about 13 frames
        if !(1..=0x40000).contains(&nops) {
            return self.error_at(loc, "a duration is a number of nops, from 1 to 262144");
        }
        Ok(nops as u32)
    }

    fn exact(&mut self, loc: Loc) -> Result<()> {
        let nops = self.duration()?;
        let id = self.new_label();
        let turn = ["for", "while", "do"].iter().any(|word| self.is(word));
        let timer = Timer {
            id,
            nops,
            turn,
            loc
        };
        if turn {
            self.cur().turn = Some(timer);
            self.sub_statement()?;
        }
        else if self.is("{") {
            self.emit(Stmt::Timer(timer));
            let outside = self.cur().block;
            self.enter(BlockKind::Exact);
            self.sub_statement()?;
            self.cur().block = outside;
        }
        else {
            return self.error("`{` or a loop is expected");
        }
        self.emit(Stmt::TimerEnd(id));
        Ok(())
    }

    pub(super) fn statement(&mut self) -> Result<()> {
        self.nested(Self::statement_inside)
    }

    fn statement_inside(&mut self) -> Result<()> {
        let token = self.peek().clone();
        let loc = token.loc;
        if self.at_end() {
            return self.error("a statement is expected");
        }
        self.cur().temporaries = 0;
        if token.kind == Kind::IncludeAsm {
            return self.error("`#include_asm` is for a whole file, outside of the functions");
        }
        if token.kind == Kind::Asm {
            self.pos += 1;
            self.take(";");
            self.emit(Stmt::Line(loc));
            self.emit(Stmt::Asm(token.text));
            return Ok(());
        }
        if token.kind == Kind::Ident && self.peek_at(1).is(":") && !is_keyword(&token.text) {
            return self.label(&token);
        }
        if !self.is("{") && !self.is(";") {
            self.emit(Stmt::Line(loc));
        }
        self.pos += 1;
        match &*token.text {
            "{" if token.kind == Kind::Punct => {
                self.scopes.push(Scope::default());
                self.block_items()?;
                self.scopes.pop();
            },
            ";" if token.kind == Kind::Punct => {},
            "if" if token.kind == Kind::Ident => {
                let cond = self.condition()?;
                let (no, end) = (self.new_label(), self.new_label());
                self.emit(Stmt::Branch {
                    cond,
                    when: false,
                    target: no
                });
                self.sub_statement()?;
                if self.take("else") {
                    self.emit(Stmt::Jump(end));
                    self.emit(Stmt::Label(no));
                    self.sub_statement()?;
                }
                else {
                    self.emit(Stmt::Label(no));
                }
                self.emit(Stmt::Label(end));
            },
            "while" if token.kind == Kind::Ident => {
                let cond = self.condition()?;
                let (body, next, end) = (self.new_label(), self.new_label(), self.new_label());
                // the condition is at the end: one jump per iteration
                if cond.as_const().is_none() {
                    self.emit(Stmt::Jump(next));
                }
                else {
                    self.emit(Stmt::Branch {
                        cond: cond.clone(),
                        when: false,
                        target: end
                    });
                }
                self.emit(Stmt::Label(body));
                self.loop_body(end, next)?;
                self.emit(Stmt::Label(next));
                self.emit(Stmt::Line(loc));
                self.emit(Stmt::Branch {
                    cond,
                    when: true,
                    target: body
                });
                self.emit(Stmt::Label(end));
            },
            "do" if token.kind == Kind::Ident => {
                let (body, next, end) = (self.new_label(), self.new_label(), self.new_label());
                self.emit(Stmt::Label(body));
                self.loop_body(end, next)?;
                self.emit(Stmt::Label(next));
                self.expect("while")?;
                self.cur().temporaries = 0;
                let cond = self.condition()?;
                self.expect(";")?;
                self.emit(Stmt::Branch {
                    cond,
                    when: true,
                    target: body
                });
                self.emit(Stmt::Label(end));
            },
            "for" if token.kind == Kind::Ident => self.for_statement(loc)?,
            "switch" if token.kind == Kind::Ident => self.switch_statement()?,
            "case" | "default" if token.kind == Kind::Ident => self.case(&token)?,
            "break" | "continue" if token.kind == Kind::Ident => {
                self.expect(";")?;
                let is_break = &*token.text == "break";
                let block = self.cur().block;
                let target = self.cur().loops.iter().rev().find_map(|l| {
                    if is_break {
                        Some((l.break_to, l.block))
                    }
                    else {
                        l.continue_to.map(|to| (to, l.block))
                    }
                });
                let Some((target, target_block)) = target
                else {
                    return self.error_at(loc, "there is no loop here");
                };
                if target_block != block {
                    let message = self.bad_jump(block, target_block);
                    return self.error_at(loc, message);
                }
                self.emit(Stmt::Jump(target));
            },
            "goto" if token.kind == Kind::Ident => {
                let name = self.ident()?;
                self.expect(";")?;
                let label = self.named_label(&name, false)?;
                self.emit(Stmt::Jump(label));
            },
            "return" if token.kind == Kind::Ident => {
                let block = self.cur().block;
                if block != 0 {
                    let message = self.bad_jump(block, 0);
                    return self.error_at(loc, message);
                }
                let ret = self.cur().ret.clone();
                if self.take(";") {
                    if ret != Type::Void {
                        return self.error_at(loc, "a value has to be returned");
                    }
                    self.emit(Stmt::Return(None));
                }
                else {
                    let value_loc = self.loc();
                    let value = self.expression()?;
                    if ret == Type::Void {
                        return self.error_at(value_loc, "this function returns nothing");
                    }
                    let value = self.convert(value, &ret, value_loc)?;
                    self.expect(";")?;
                    self.emit(Stmt::Return(Some(value)));
                }
            },
            "__bare_metal" if token.kind == Kind::Ident => {
                if self.cur().bare {
                    return self.error_at(loc, "the machine is already yours here");
                }
                let outside = self.cur().block;
                self.enter(BlockKind::Bare);
                let current = self.cur();
                current.bare = true;
                current.first_block.get_or_insert(loc);
                self.emit(Stmt::Takeover);
                if !self.is("{") {
                    return self.error("`{` is expected");
                }
                self.sub_statement()?;
                self.emit(Stmt::Release);
                let current = self.cur();
                current.bare = false;
                current.block = outside;
            },
            "__exact" if token.kind == Kind::Ident => self.exact(loc)?,
            "__wait" if token.kind == Kind::Ident => {
                let nops = self.duration()?;
                self.expect(";")?;
                self.emit(Stmt::Wait(nops));
            },
            _ => {
                self.pos -= 1;
                self.expression_statement()?;
                self.expect(";")?;
            }
        }
        Ok(())
    }

    /// What is left of a value nobody uses
    pub(super) fn for_effects(value: Value) -> Expr {
        if value.lvalue && value.volatile && value.ty.is_scalar() {
            return volatile_load(value.ty.width(), value.expr);
        }
        without_result(value.expr)
    }

    fn expression_statement(&mut self) -> Result<()> {
        self.cur().temporaries = 0;
        let value = self.expression()?;
        let expr = Self::for_effects(value);
        if !expr.is_pure() {
            self.emit(Stmt::Expr(expr));
        }
        Ok(())
    }

    fn for_statement(&mut self, loc: Loc) -> Result<()> {
        self.scopes.push(Scope::default());
        self.expect("(")?;
        if self.starts_type(&self.peek().clone()) {
            self.local_declarations()?;
        }
        else if !self.take(";") {
            self.expression_statement()?;
            self.expect(";")?;
        }
        let (body, next, test, end) = (
            self.new_label(),
            self.new_label(),
            self.new_label(),
            self.new_label()
        );
        self.cur().temporaries = 0;
        let cond = if self.is(";") {
            constant(Width::B, 1)
        }
        else {
            self.condition_value()?
        };
        self.expect(";")?;
        // the last part is read now, and written after the body
        let step_body = std::mem::take(&mut self.cur().body);
        if !self.is(")") {
            self.expression_statement()?;
        }
        let step = std::mem::replace(&mut self.cur().body, step_body);
        self.expect(")")?;

        if cond.as_const().is_none() {
            self.emit(Stmt::Jump(test));
        }
        else {
            self.emit(Stmt::Branch {
                cond: cond.clone(),
                when: false,
                target: end
            });
        }
        self.emit(Stmt::Label(body));
        self.loop_body(end, next)?;
        self.emit(Stmt::Label(next));
        self.emit(Stmt::Line(loc));
        self.cur().body.extend(step);
        self.emit(Stmt::Label(test));
        self.emit(Stmt::Branch {
            cond,
            when: true,
            target: body
        });
        self.emit(Stmt::Label(end));
        self.scopes.pop();
        Ok(())
    }

    fn switch_statement(&mut self) -> Result<()> {
        self.expect("(")?;
        let loc = self.loc();
        let value = self.expression()?;
        let value = self.rvalue(value, loc)?;
        self.expect(")")?;
        if !value.ty.is_integer() {
            return self.error_at(loc, "an integer is expected");
        }
        // compared as bytes when it is one
        let (ty, value) = (value.ty, value.expr);
        let (dispatch, end) = (self.new_label(), self.new_label());
        self.emit(Stmt::Jump(dispatch));
        // the value is computed after the body is read, but before it is run
        let block = self.cur().block;
        self.cur().switches.push(SwitchCases {
            ty,
            cases: Vec::new(),
            default: None,
            block
        });
        self.cur().loops.push(Loop {
            break_to: end,
            continue_to: None,
            block
        });
        self.sub_statement()?;
        self.cur().loops.pop();
        let switch = self.cur().switches.pop().unwrap();
        self.emit(Stmt::Jump(end));
        self.emit(Stmt::Label(dispatch));
        self.emit(Stmt::Switch {
            value,
            cases: switch.cases,
            default: switch.default.unwrap_or(end)
        });
        self.emit(Stmt::Label(end));
        Ok(())
    }

    pub(super) fn case(&mut self, token: &Token) -> Result<()> {
        let value = if token.is("case") {
            let loc = self.loc();
            Some((self.constant_expression()?, loc))
        }
        else {
            None
        };
        self.expect(":")?;
        let label = self.new_label();
        let block = self.cur().block;
        let Some(switch) = self.cur().switches.last_mut()
        else {
            return self.error_at(token.loc, "there is no `switch` here");
        };
        let of_switch = switch.block;
        if of_switch != block {
            let message = self.bad_jump(of_switch, block);
            return self.error_at(token.loc, message);
        }
        let switch = self.cur().switches.last_mut().expect("it was there");
        match value {
            Some((value, loc)) => {
                let width = switch.ty.width();
                let fits = match &switch.ty {
                    Type::Int {
                        bytes: 1,
                        signed: true
                    } => (-128..128).contains(&value),
                    Type::Int { bytes: 1, .. } | Type::Bool => (0..256).contains(&value),
                    _ => true
                };
                let key = constant(width, value).as_const().unwrap();
                if fits {
                    if switch.cases.iter().any(|(k, _)| *k == key) {
                        return self.error_at(loc, "this case already exists");
                    }
                    switch.cases.push((key, label));
                }
                // else it cannot happen, but the code may still be entered from above
            },
            None => {
                if switch.default.is_some() {
                    return self.error_at(token.loc, "there is already a `default`");
                }
                switch.default = Some(label);
            }
        }
        self.emit(Stmt::Label(label));
        if self.is("}") {
            return Ok(());
        }
        self.statement()
    }

    fn named_label(&mut self, name: &Token, defines: bool) -> Result<Label> {
        let fresh = self.new_label();
        let current = self.cur();
        let block = current.block;
        let known = current
            .labels
            .entry(name.text.clone())
            .or_insert(NamedLabel {
                label: fresh,
                defined: false,
                block,
                loc: name.loc
            });
        let (label, already, known_block) = (known.label, known.defined, known.block);
        let other_block = known_block != block;
        known.defined |= defines;
        if other_block {
            let deepest = self.cur().blocks[block.max(known_block) - 1];
            let kind = match deepest {
                BlockKind::Bare => "a `__bare_metal`",
                BlockKind::Exact => "an `__exact`"
            };
            return self.error_at(
                name.loc,
                format!("a `goto` cannot enter or leave {kind} block")
            );
        }
        if defines && already {
            return self.error_at(
                name.loc,
                format!("the label `{}` already exists", name.text)
            );
        }
        Ok(label)
    }

    pub(super) fn label(&mut self, name: &Token) -> Result<()> {
        self.pos += 2;
        let label = self.named_label(name, true)?;
        self.emit(Stmt::Label(label));
        if self.is("}") {
            return Ok(());
        }
        self.statement()
    }
}

/// `x++` computes the old value for nobody
fn without_result(expr: Expr) -> Expr {
    match expr.kind {
        ExprKind::Comma(a, b) if b.is_pure() => {
            let mut a = without_result(*a);
            if let ExprKind::Load(from) = &b.kind
                && let ExprKind::Addr(sym, 0) = &from.kind
                && sym.contains(".__tmp")
            {
                forget(&mut a, sym);
            }
            a
        },
        kind => Expr { kind, ..expr }
    }
}

/// Nobody reads `sym`: do not write it
fn forget(e: &mut Expr, sym: &Sym) {
    if let ExprKind::Assign(to, value) = &mut e.kind
        && matches!(&to.kind, ExprKind::Addr(s, 0) if s == sym)
    {
        *e = (**value).clone();
    }
    match &mut e.kind {
        ExprKind::Assign(_, a)
        | ExprKind::ZExt(a)
        | ExprKind::SExt(a)
        | ExprKind::Trunc(a)
        | ExprKind::Bin(_, a, _) => forget(a, sym),
        ExprKind::Comma(_, b) => forget(b, sym),
        _ => {}
    }
}
