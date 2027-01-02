//! Expressions and their conversions

use super::*;

impl Parser<'_> {
    pub(super) fn constant_expression(&mut self) -> Result<i64> {
        let loc = self.loc();
        let value = self.constant_context(Self::conditional)?;
        if value.lvalue {
            return self.error_at(loc, "a constant is expected");
        }
        let expr = self.evaluated(value.expr, loc)?;
        match expr.as_const() {
            Some(v) if value.ty.is_signed() => Ok(expr.width.signed(v)),
            Some(v) => Ok(v as i64),
            None => self.error_at(loc, "a constant is expected")
        }
    }

    /// Read what has to be known while compiling, as if it was out of the functions
    pub(super) fn constant_context<T>(
        &mut self,
        read: impl FnOnce(&mut Self) -> Result<T>
    ) -> Result<T> {
        let current = self.current.take();
        let result = read(self);
        self.current = current;
        result
    }

    /// Replace the calls by their results, and the elements of the constants by their values
    pub(super) fn evaluated(&self, mut e: Expr, loc: Loc) -> Result<Expr> {
        const MAX_STEPS: usize = 1_000_000;
        let mut useful = false;
        e.visit(&mut |e| useful |= matches!(e.kind, ExprKind::Call(_) | ExprKind::Load(_)));
        if !useful {
            return Ok(e);
        }
        let front = &self.front;
        let constants: Vec<Data> = front
            .globals
            .iter()
            .filter(|(_, global)| global.cells.is_some())
            .filter_map(|(sym, global)| {
                let size = front.structs.size_of(&global.ty)?;
                Some(global.data(sym, size))
            })
            .collect();
        let mut evaluator = Evaluator::new(
            front.functions.iter().filter_map(|f| f.runnable()),
            front.data.iter().chain(&constants),
            Access::Constants
        );
        let mut failure = None;
        replace_known(&mut e, &mut |e| {
            let call = match &e.kind {
                ExprKind::Call(call) => call,
                ExprKind::Load(_) => return evaluator.read(e),
                _ => return None
            };
            let Callee::Sym(name) = &call.callee
            else {
                return None;
            };
            let args: Option<Vec<u32>> = call.args.iter().map(|(e, _)| e.as_const()).collect();
            match evaluator.run(name, &args?, MAX_STEPS) {
                Ok(result) => result,
                Err(why) => {
                    failure.get_or_insert(why);
                    None
                }
            }
        });
        match failure {
            Some(why) => {
                let diagnostic = Diagnostic::new(loc, "this has to be known while compiling");
                Err(diagnostic.note(why.loc.unwrap_or(loc), why.message))
            },
            None => Ok(e)
        }
    }

    /// The value of something: what is in a variable, the address of an array
    pub(super) fn rvalue(&mut self, value: Value, loc: Loc) -> Result<Value> {
        match &value.ty {
            Type::Array(of, _) => {
                let of = value.qualified((**of).clone());
                Ok(Value::new(of.ptr(), value.expr))
            },
            Type::Func(ty) => {
                // the address of a routine of the firmware is a number: remember who it is
                if ty.attributes.at.is_some() {
                    for f in &mut self.front.functions {
                        f.address_used |= f.ty.attributes.at == ty.attributes.at;
                    }
                }
                let expr = value.expr;
                Ok(Value::new(value.ty.ptr(), expr))
            },
            Type::Struct(_) => {
                self.error_at(
                    loc,
                    "a struct can only be copied to another one: use its members or its address"
                )
            },
            _ if value.lvalue => {
                Ok(Value::new(
                    value.ty.clone(),
                    if value.volatile {
                        volatile_load(value.ty.width(), value.expr)
                    }
                    else {
                        load(value.ty.width(), value.expr)
                    }
                ))
            },
            _ => Ok(value)
        }
    }

    /// A function can then be called by a pointer of another type
    fn note_conversion(&mut self, from: &Type, to: &Type) {
        if let Type::Ptr(function) = from
            && let Type::Func(ty) = &**function
            && from != to
            && *to != Type::Bool
            && !self.front.converted.contains(ty)
        {
            self.front.converted.push(ty.clone());
        }
    }

    fn cast_scalar(&self, expr: Expr, from: &Type, to: &Type) -> Expr {
        if *to == Type::Bool {
            return if *from == Type::Bool {
                expr
            }
            else {
                boolean(expr)
            };
        }
        resize(expr, to.width(), from.is_signed())
    }

    /// The implicit conversion of an assignment
    pub(super) fn convert(&mut self, value: Value, to: &Type, loc: Loc) -> Result<Expr> {
        let to = to.plain();
        let value = self.rvalue(value, loc)?;
        let compatible = match (to, &value.ty) {
            (Type::Bool, from) => from.is_scalar(),
            (to, from) if to.is_integer() && from.is_integer() => true,
            (Type::Ptr(a), Type::Ptr(b)) => a == b || **a == Type::Void || **b == Type::Void,
            (Type::Ptr(_), _) => value.zero,
            _ => false
        };
        if !compatible {
            return self.error_at(
                loc,
                format!(
                    "`{}` is expected, not `{}`",
                    self.show(to),
                    self.show(&value.ty)
                )
            );
        }
        self.note_conversion(&value.ty, to);
        if let (Type::Ptr(new), Type::Ptr(old)) = (to, &value.ty)
            && old.is_const()
            && !new.is_const()
            && !self.runs_while_compiling()
        {
            let message = format!(
                "`const` is lost: `{}` is given as a `{}`",
                self.show(&value.ty),
                self.show(to)
            );
            self.front.warnings.push(Diagnostic::new(loc, message));
        }
        if let (Type::Int { .. }, Some(number)) = (to, value.expr.as_const())
            && to.width() < value.expr.width
            // `~0x80` is a byte whose bits are inverted
            && let lost = number >> to.width().bits()
            && lost != 0
            && lost != value.expr.width.biggest() >> to.width().bits()
        {
            let number_as = |signed, width: Width| {
                match signed {
                    true => width.signed(number),
                    false => (number & width.biggest()) as i64
                }
            };
            let message = format!(
                "{} does not fit in `{}`: {} is kept",
                number_as(value.ty.is_signed(), value.expr.width),
                self.show(to),
                number_as(to.is_signed(), to.width())
            );
            self.front.warnings.push(Diagnostic::new(loc, message));
        }
        Ok(self.cast_scalar(value.expr, &value.ty, to))
    }

    /// Small integers are computed as `int`
    fn promote(&self, value: Value) -> Value {
        match value.ty {
            Type::Bool | Type::Int { bytes: 1, .. } => {
                let expr = extend(value.expr, value.ty.is_signed());
                Value::new(INT, expr)
            },
            _ => value
        }
    }

    pub(super) fn expression(&mut self) -> Result<Value> {
        let mut value = self.assignment()?;
        while self.take(",") {
            let loc = self.loc();
            let next = self.assignment()?;
            let next = if next.ty == Type::Void {
                next
            }
            else {
                self.rvalue(next, loc)?
            };
            value = Value::new(next.ty, comma(Self::for_effects(value), next.expr));
        }
        Ok(value)
    }

    pub(super) fn assignment(&mut self) -> Result<Value> {
        self.nested(Self::assignment_inside)
    }

    fn assignment_inside(&mut self) -> Result<Value> {
        let loc = self.loc();
        let left = self.conditional()?;
        let token = self.peek().clone();
        if self.at_end() || token.kind != Kind::Punct {
            return Ok(left);
        }
        if token.is("=") {
            self.pos += 1;
            self.check_lvalue(&left, loc)?;
            let value_loc = self.loc();
            let value = self.assignment()?;
            if matches!(left.ty, Type::Struct(_)) {
                let from = self.struct_value(value, &left.ty, value_loc)?;
                let size = self.size_of(&left.ty, loc)?;
                return Ok(Value::lvalue(left.ty, copy(left.expr, from, size)));
            }
            let value = self.convert(value, &left.ty, value_loc)?;
            return Ok(Value::new(left.ty, assign(left.expr, value)));
        }
        let Some(op) = token
            .text
            .strip_suffix('=')
            .filter(|op| {
                matches!(
                    *op,
                    "+" | "-" | "*" | "/" | "%" | "&" | "|" | "^" | "<<" | ">>"
                )
            })
            .map(str::to_owned)
        else {
            return Ok(left);
        };
        self.pos += 1;
        self.check_lvalue(&left, loc)?;
        let value_loc = self.loc();
        let right = self.assignment()?;
        let right = self.rvalue(right, value_loc)?;
        self.update(left, loc, |parser, old| parser.binary(&op, old, right, loc))
    }

    /// The address of a struct to copy
    pub(super) fn struct_value(&self, value: Value, ty: &Type, loc: Loc) -> Result<Expr> {
        if value.ty != *ty {
            return self.error_at(
                loc,
                format!(
                    "`{}` is expected, not `{}`",
                    self.show(ty),
                    self.show(&value.ty)
                )
            );
        }
        Ok(value.expr)
    }

    /// Replace what is in `target`. Its address is computed once.
    fn update(
        &mut self,
        target: Value,
        loc: Loc,
        new: impl FnOnce(&mut Self, Value) -> Result<Value>
    ) -> Result<Value> {
        let fixed = matches!(target.expr.kind, ExprKind::Addr(..) | ExprKind::Const(_));
        let (before, address) = if fixed {
            (None, target.expr)
        }
        else {
            let tmp = self.temporary(Width::W, loc)?;
            (Some(assign(tmp.clone(), target.expr)), load(Width::W, tmp))
        };
        let ty = target.ty;
        let mut old = Value::lvalue(ty.clone(), address.clone());
        old.volatile = target.volatile;
        let old = self.rvalue(old, loc)?;
        let value = new(self, old)?;
        let value = self.convert(value, &ty, loc)?;
        let mut expr = assign(address, value);
        if let Some(before) = before {
            expr = comma(before, expr);
        }
        Ok(Value::new(ty, expr))
    }

    fn check_lvalue(&self, value: &Value, loc: Loc) -> Result<()> {
        if !value.lvalue
            || matches!(value.ty, Type::Array(..) | Type::Func(_))
            || matches!(value.expr.kind, ExprKind::Copy { .. })
        {
            return self.error_at(loc, "this cannot be modified");
        }
        if value.constant && !self.runs_while_compiling() {
            return self.error_at(loc, "this is `const`: it cannot be modified");
        }
        Ok(())
    }

    /// In a `__compile_time` function, that gives their values to the `const` variables
    fn runs_while_compiling(&self) -> bool {
        self.current.as_ref().is_some_and(|c| c.compile_time)
    }

    fn conditional(&mut self) -> Result<Value> {
        self.nested(Self::conditional_inside)
    }

    fn conditional_inside(&mut self) -> Result<Value> {
        let loc = self.loc();
        let cond_value = self.binary_expression(0)?;
        if !self.take("?") {
            return Ok(cond_value);
        }
        let condition = self.truth_of(cond_value, loc)?;
        let yes_loc = self.loc();
        let yes = self.expression()?;
        self.expect(":")?;
        let no_loc = self.loc();
        let no = self.conditional()?;
        if yes.ty == Type::Void && no.ty == Type::Void {
            return Ok(Value::new(Type::Void, cond(condition, yes.expr, no.expr)));
        }
        if matches!(yes.ty, Type::Struct(_)) && yes.ty == no.ty {
            // without `lvalue`, as it cannot be modified
            let mut value = Value::new(yes.ty, cond(condition, yes.expr, no.expr));
            value.lvalue = false;
            return Ok(value);
        }
        let yes = self.rvalue(yes, yes_loc)?;
        let no = self.rvalue(no, no_loc)?;
        let ty = match (&yes.ty, &no.ty) {
            (a, b) if a.is_integer() && b.is_integer() => common(a, b),
            // a null pointer has no type of its own
            (Type::Ptr(_), Type::Ptr(_)) if yes.zero => no.ty.clone(),
            (Type::Ptr(_), Type::Ptr(_)) if no.zero => yes.ty.clone(),
            (Type::Ptr(a), Type::Ptr(_)) if **a == Type::Void => yes.ty.clone(),
            (Type::Ptr(a), Type::Ptr(b)) if a == b && a.is_const() => yes.ty.clone(),
            (Type::Ptr(_), Type::Ptr(_)) => no.ty.clone(),
            (Type::Ptr(_), _) => yes.ty.clone(),
            _ => no.ty.clone()
        };
        let yes = self.convert(yes, &ty, yes_loc)?;
        let no = self.convert(no, &ty, no_loc)?;
        Ok(Value::new(ty, cond(condition, yes, no)))
    }

    fn binary_expression(&mut self, level: usize) -> Result<Value> {
        const LEVELS: &[&[&str]] = &[
            &["||"],
            &["&&"],
            &["|"],
            &["^"],
            &["&"],
            &["==", "!="],
            &["<", ">", "<=", ">="],
            &["<<", ">>"],
            &["+", "-"],
            &["*", "/", "%"]
        ];
        let Some(operators) = LEVELS.get(level)
        else {
            return self.cast();
        };
        let loc = self.loc();
        let mut left = self.binary_expression(level + 1)?;
        while let Some(op) = operators.iter().find(|op| self.is(op)) {
            let op_loc = self.next().loc;
            let right_loc = self.loc();
            let right = self.binary_expression(level + 1)?;
            if matches!(*op, "&&" | "||") {
                let a = self.truth_of(left, loc)?;
                let b = self.truth_of(right, right_loc)?;
                let result = if *op == "&&" { land(a, b) } else { lor(a, b) };
                left = Value::new(INT, extend(result, false));
                continue;
            }
            let a = self.rvalue(left, loc)?;
            let b = self.rvalue(right, right_loc)?;
            left = self.binary(op, a, b, op_loc)?;
        }
        Ok(left)
    }

    fn binary(&mut self, op: &str, a: Value, b: Value, loc: Loc) -> Result<Value> {
        let bad = |parser: &Self, a: &Value, b: &Value| {
            parser.error_at(
                loc,
                format!(
                    "`{op}` has no meaning between `{}` and `{}`",
                    parser.show(&a.ty),
                    parser.show(&b.ty)
                )
            )
        };
        let compare = match op {
            "==" => Some(CmpOp::Eq),
            "!=" => Some(CmpOp::Ne),
            "<" => Some(CmpOp::Lt),
            "<=" => Some(CmpOp::Le),
            ">" => Some(CmpOp::Gt),
            ">=" => Some(CmpOp::Ge),
            _ => None
        };
        // pointers
        if let Type::Ptr(to) = &a.ty
            && matches!(op, "+" | "-")
            && b.ty.is_integer()
        {
            let size = self.size_of(to, loc)?;
            let index = resize(b.expr, Width::W, b.ty.is_signed());
            let index = bin(BinOp::Mul, index, constant(Width::W, size as i64));
            let op = if op == "+" { BinOp::Add } else { BinOp::Sub };
            return Ok(Value::new(a.ty.clone(), bin(op, a.expr, index)));
        }
        if matches!(b.ty, Type::Ptr(_)) && op == "+" && a.ty.is_integer() {
            return self.binary(op, b, a, loc);
        }
        if let (Type::Ptr(x), Type::Ptr(y)) = (&a.ty, &b.ty)
            && op == "-"
            && x == y
        {
            let size = self.size_of(x, loc)?;
            let bytes = bin(BinOp::Sub, a.expr, b.expr);
            // the division is exact
            let count = if size.is_power_of_two() {
                bin(
                    BinOp::Shr { signed: true },
                    bytes,
                    constant(Width::B, size.trailing_zeros() as i64)
                )
            }
            else {
                bin(
                    BinOp::Div { signed: true },
                    bytes,
                    constant(Width::W, size as i64)
                )
            };
            return Ok(Value::new(INT, count));
        }
        if let Some(compare) = compare
            && (matches!(a.ty, Type::Ptr(_)) || matches!(b.ty, Type::Ptr(_)))
        {
            let compatible = match (&a.ty, &b.ty) {
                (Type::Ptr(x), Type::Ptr(y)) => x == y || **x == Type::Void || **y == Type::Void,
                _ => a.zero || b.zero
            };
            if !compatible {
                return bad(self, &a, &b);
            }
            let word = |e| resize(e, Width::W, false);
            let result = cmp(compare, false, word(a.expr), word(b.expr));
            return Ok(Value::new(INT, extend(result, false)));
        }
        if !a.ty.is_integer() || !b.ty.is_integer() {
            return bad(self, &a, &b);
        }

        if matches!(op, "<<" | ">>") {
            let a = self.promote(a);
            let count = trunc(b.expr);
            let op = if op == "<<" {
                BinOp::Shl
            }
            else {
                BinOp::Shr {
                    signed: a.ty.is_signed()
                }
            };
            return Ok(Value::new(a.ty, bin(op, a.expr, count)));
        }
        if let Some(compare) = compare {
            self.warn_useless_comparison(compare, &a, &b, loc);
            self.warn_useless_comparison(compare.swapped(), &b, &a, loc);
        }
        let ty = common(&a.ty, &b.ty);
        let signed = ty.is_signed();
        let x = resize(a.expr, ty.width(), a.ty.is_signed());
        let y = resize(b.expr, ty.width(), b.ty.is_signed());
        if let Some(compare) = compare {
            return Ok(Value::new(INT, extend(cmp(compare, signed, x, y), false)));
        }
        if matches!(op, "/" | "%") && y.as_const() == Some(0) {
            return self.error_at(loc, "division by 0");
        }
        let op = match op {
            "+" => BinOp::Add,
            "-" => BinOp::Sub,
            "*" => BinOp::Mul,
            "/" => BinOp::Div { signed },
            "%" => BinOp::Mod { signed },
            "&" => BinOp::And,
            "|" => BinOp::Or,
            _ => BinOp::Xor
        };
        if signed {
            self.warn_overflow(op, &x, &y, loc);
        }
        Ok(Value::new(ty, bin(op, x, y)))
    }

    /// `100 * 4096` has 16 bits, even when it goes in a `long`
    fn warn_overflow(&mut self, op: BinOp, x: &Expr, y: &Expr, loc: Loc) {
        let (Some(a), Some(b)) = (x.as_const(), y.as_const())
        else {
            return;
        };
        let (a, b) = (x.width.signed(a), x.width.signed(b));
        let exact = match op {
            BinOp::Add => a + b,
            BinOp::Sub => a - b,
            BinOp::Mul => a * b,
            _ => return
        };
        let bits = x.width.bits();
        if x.width.signed(exact as u32) != exact {
            let advice = if bits == 16 {
                ": write `L` after a number to have 32 bits"
            }
            else {
                ""
            };
            self.front.warnings.push(Diagnostic::new(
                loc,
                format!("{exact} does not fit in {bits} bits{advice}")
            ));
        }
    }

    /// `i < 300` never ends a loop when `i` is a byte
    fn warn_useless_comparison(&mut self, op: CmpOp, small: &Value, number: &Value, loc: Loc) {
        let (Type::Int { bytes, signed }, ExprKind::Load(_) | ExprKind::Volatile(_)) =
            (&small.ty, &small.expr.kind)
        else {
            return;
        };
        let Some(value) = number.expr.as_const()
        else {
            return;
        };
        let width = number.expr.width;
        // it must be computed with more bits than the small one has
        if small.expr.width >= width.max(Width::W) || width == Width::B {
            return;
        }
        let half = 1i64 << (*bytes as u32 * 8 - 1);
        let (min, max) = if *signed {
            (-half, half - 1)
        }
        else {
            (0, 2 * half - 1)
        };
        let value = match number.ty.is_signed() {
            true => width.signed(value),
            // the small one would lose its sign first
            false if *signed => return,
            false => value as i64
        };
        if (min..=max).contains(&value) {
            return;
        }
        let result = match op {
            CmpOp::Eq => false,
            CmpOp::Ne => true,
            CmpOp::Lt | CmpOp::Le => value > max,
            CmpOp::Gt | CmpOp::Ge => value < min
        };
        let message = format!(
            "this is always {result}: `{}` goes from {min} to {max}, and the other operand is {value}",
            self.show(&small.ty)
        );
        self.front.warnings.push(Diagnostic::new(loc, message));
    }

    fn cast(&mut self) -> Result<Value> {
        self.nested(Self::cast_inside)
    }

    fn cast_inside(&mut self) -> Result<Value> {
        if self.is("(") && self.starts_type(&self.peek_at(1).clone()) {
            let loc = self.loc();
            self.pos += 1;
            let ty = self.type_name()?;
            self.expect(")")?;
            if self.is("{") {
                return self.error("compound literals are not supported");
            }
            let value = self.cast()?;
            if ty == Type::Void {
                return Ok(Value::new(Type::Void, Self::for_effects(value)));
            }
            let value = self.rvalue(value, loc)?;
            if !ty.is_scalar() || !value.ty.is_scalar() {
                return self.error_at(
                    loc,
                    format!(
                        "`{}` cannot be converted to `{}`",
                        self.show(&value.ty),
                        self.show(&ty)
                    )
                );
            }
            self.note_conversion(&value.ty, &ty);
            let null = value.zero && matches!(ty.plain(), Type::Ptr(to) if **to == Type::Void);
            let expr = self.cast_scalar(value.expr, &value.ty, &ty);
            let mut value = Value::new(ty, expr);
            value.zero |= null;
            return Ok(value);
        }
        self.unary()
    }

    fn unary(&mut self) -> Result<Value> {
        let token = self.peek().clone();
        let loc = token.loc;
        if self.at_end() {
            return self.error("an expression is expected");
        }
        if token.is("sizeof") {
            self.pos += 1;
            let ty = if self.is("(") && self.starts_type(&self.peek_at(1).clone()) {
                self.pos += 1;
                let ty = self.type_name()?;
                self.expect(")")?;
                ty
            }
            else {
                // it is not evaluated
                self.unary()?.ty
            };
            let size = self.size_of(&ty, loc)?;
            return Ok(Value::new(UINT, constant(Width::W, size as i64)));
        }
        if token.kind != Kind::Punct {
            return self.postfix();
        }
        match &*token.text {
            "++" | "--" => {
                self.pos += 1;
                let target = self.unary()?;
                self.check_lvalue(&target, loc)?;
                let op = &token.text[..1];
                self.update(target, loc, |parser, old| {
                    parser.binary(op, old, Value::new(INT, constant(Width::W, 1)), loc)
                })
            },
            "&" => {
                self.pos += 1;
                let value = self.cast()?;
                if matches!(value.ty, Type::Func(_)) {
                    return self.rvalue(value, loc);
                }
                if !value.lvalue || matches!(value.expr.kind, ExprKind::Copy { .. }) {
                    return self.error_at(loc, "this has no address");
                }
                let ty = value.qualified(value.ty.clone());
                Ok(Value::new(ty.ptr(), value.expr))
            },
            "*" => {
                self.pos += 1;
                let value = self.cast()?;
                let value = self.rvalue(value, loc)?;
                self.dereference(value, loc)
            },
            "+" | "-" | "~" => {
                self.pos += 1;
                let value = self.cast()?;
                let value = self.rvalue(value, loc)?;
                if !value.ty.is_integer() {
                    return self.error_at(loc, "an integer is expected");
                }
                let value = self.promote(value);
                Ok(Value::new(
                    value.ty,
                    match &*token.text {
                        "+" => value.expr,
                        "-" => neg(value.expr),
                        _ => not(value.expr)
                    }
                ))
            },
            "!" => {
                self.pos += 1;
                let value = self.cast()?;
                let value = self.truth_of(value, loc)?;
                Ok(Value::new(INT, extend(lnot(value), false)))
            },
            _ => self.postfix()
        }
    }

    fn dereference(&mut self, value: Value, loc: Loc) -> Result<Value> {
        let Type::Ptr(to) = &value.ty
        else {
            return self.error_at(loc, format!("`{}` is not a pointer", self.show(&value.ty)));
        };
        match to.plain() {
            Type::Void => self.error_at(loc, "a `void *` has to be converted first"),
            Type::Func(_) => Ok(Value::new((**to).clone(), value.expr)),
            _ => Ok(Value::lvalue((**to).clone(), value.expr))
        }
    }

    fn postfix(&mut self) -> Result<Value> {
        let start = self.peek().clone();
        let mut value = self.primary()?;
        loop {
            let loc = self.loc();
            if self.take("[") {
                let index_loc = self.loc();
                // the elements of a local array are not seen as an address taken:
                // the array does not go out of the function
                let base = self.rvalue(value, loc)?;
                let index = self.expression()?;
                let index = self.rvalue(index, index_loc)?;
                self.expect("]")?;
                let element = self.binary("+", base, index, loc)?;
                value = self.dereference(element, loc)?;
            }
            else if self.take("(") {
                value = self.call(value, start.loc)?;
            }
            else if self.is(".") || self.is("->") {
                let arrow = self.next().is("->");
                let name = self.ident()?;
                if arrow {
                    value = self.rvalue(value, loc)?;
                    value = self.dereference(value, loc)?;
                }
                let Type::Struct(id) = value.ty
                else {
                    return self.error_at(loc, format!("`{}` has no member", self.show(&value.ty)));
                };
                self.size_of(&value.ty, loc)?;
                let Some((ty, offset)) = self.front.structs.member(id, &name.text)
                else {
                    return self.error_at(
                        name.loc,
                        format!("`{}` has no member `{}`", self.show(&value.ty), name.text)
                    );
                };
                let ty = value.qualified(ty);
                let address = bin(BinOp::Add, value.expr, constant(Width::W, offset as i64));
                value = Value::lvalue(ty, address);
            }
            else if self.is("++") || self.is("--") {
                let op = self.next().text[..1].to_owned();
                self.check_lvalue(&value, loc)?;
                let ty = value.ty.clone();
                let tmp = self.temporary(ty.width(), loc)?;
                let saved = tmp.clone();
                let updated = self.update(value, loc, |parser, old| {
                    // the old value is kept aside, then used
                    let keep = assign(saved.clone(), old.expr);
                    let old = Value::new(old.ty, keep);
                    parser.binary(&op, old, Value::new(INT, constant(Width::W, 1)), loc)
                })?;
                value = Value::new(
                    ty.clone(),
                    Expr {
                        width: ty.width(),
                        kind: ExprKind::Comma(
                            Box::new(updated.expr),
                            Box::new(load(ty.width(), tmp))
                        )
                    }
                );
            }
            else {
                return Ok(value);
            }
        }
    }

    fn primary(&mut self) -> Result<Value> {
        let token = self.peek().clone();
        if self.at_end() {
            return self.error("an expression is expected");
        }
        match token.kind {
            Kind::Number => {
                self.pos += 1;
                let (value, suffix) = number(&token)?;
                if suffix.contains("ll") {
                    return self.error_at(
                        token.loc,
                        "`long long` is not supported: 32 bits is the maximum"
                    );
                }
                let Ok(value) = u32::try_from(value)
                else {
                    return self.error_at(token.loc, "32 bits is the maximum: 4294967295");
                };
                // the first type that can hold it, `unsigned` only being possible when it is
                // asked for, or when the number is not decimal
                let only_unsigned = suffix.contains('u');
                let unsigned = only_unsigned || token.text.starts_with('0');
                let long = suffix.contains('l');
                let ty = match value {
                    0..=0x7FFF if !long && !only_unsigned => INT,
                    0..=0xFFFF if !long && unsigned => UINT,
                    0..=0x7FFF_FFFF if !only_unsigned => LONG,
                    _ => ULONG
                };
                let number = constant(ty.width(), value as i64);
                Ok(Value::new(ty, number))
            },
            Kind::Char => {
                self.pos += 1;
                let value = decode_char(&token)?;
                Ok(Value::new(INT, constant(Width::W, value as i64)))
            },
            Kind::Str => {
                let mut bytes = self.string()?;
                bytes.push(0);
                let size = bytes.len() as u16;
                let count = self.front.strings.len();
                let sym = self
                    .front
                    .strings
                    .entry(bytes.clone())
                    .or_insert_with(|| format!("__str{count}").into())
                    .clone();
                if self.front.strings.len() > count {
                    self.front.data.push(Data {
                        sym: sym.clone(),
                        c_name: None,
                        cells: Some(bytes.into_iter().map(Cell::Byte).collect()),
                        size,
                        constant: true,
                        align: None,
                        bank: None
                    });
                }
                Ok(Value::lvalue(
                    Type::Array(Rc::new(U8), Some(size)),
                    addr(sym)
                ))
            },
            Kind::Punct if token.is("(") => {
                self.pos += 1;
                let value = self.expression()?;
                self.expect(")")?;
                Ok(value)
            },
            Kind::Ident if !is_keyword(&token.text) => {
                self.pos += 1;
                match self.lookup(&token.text).cloned() {
                    Some(Entity::Constant(value)) => {
                        let ty = if value > 0x7FFF { UINT } else { INT };
                        Ok(Value::new(ty, constant(Width::W, value)))
                    },
                    Some(Entity::Number { value, ty }) => Ok(Value::new(ty, value)),
                    Some(Entity::Variable { address, ty }) => Ok(Value::lvalue(ty, address)),
                    Some(Entity::Function(sym)) => {
                        let ty = self.front.functions[self.front.function_index[&sym]]
                            .ty
                            .clone();
                        let address = match ty.attributes.at {
                            Some(at) => constant(Width::W, at as i64),
                            None => addr(sym)
                        };
                        // the calls need the name: see `call`
                        Ok(Value::new(Type::Func(ty), address))
                    },
                    Some(Entity::Typedef(_)) => {
                        self.error_at(token.loc, format!("`{}` is a type", token.text))
                    },
                    None if matches!(&*token.text, "true" | "false") => {
                        let value = token.is("true") as i64;
                        Ok(Value::new(Type::Bool, constant(Width::B, value)))
                    },
                    None => self.error_at(token.loc, format!("`{}` is not declared", token.text))
                }
            },
            _ => self.error(format!("an expression is expected, not `{}`", token.text))
        }
    }
}

/// The type in which two integers are computed
fn common(a: &Type, b: &Type) -> Type {
    match a.width().max(b.width()) {
        // a `long` can hold any `unsigned int`
        Width::L if *a == ULONG || *b == ULONG => ULONG,
        Width::L => LONG,
        _ if *a == UINT || *b == UINT => UINT,
        _ => INT
    }
}
