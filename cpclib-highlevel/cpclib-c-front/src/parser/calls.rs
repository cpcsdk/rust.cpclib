//! Calls, and where their arguments go

use super::*;

impl Parser<'_> {
    pub(super) fn call(&mut self, callee: Value, loc: Loc) -> Result<Value> {
        let func = match &callee.ty {
            Type::Func(func) => func.clone(),
            Type::Ptr(to) if matches!(**to, Type::Func(_)) => {
                let Type::Func(func) = &**to
                else {
                    unreachable!();
                };
                func.clone()
            },
            other => {
                return self.error_at(loc, format!("`{}` cannot be called", self.show(other)));
            }
        };
        if func.attributes.interrupt {
            return self.error_at(
                loc,
                "an `__interrupt` function is only called by the interrupts: see `set_interrupt`"
            );
        }
        let direct = matches!(callee.ty, Type::Func(_))
            .then(|| {
                match &callee.expr.kind {
                    ExprKind::Addr(sym, 0) => Some(sym.clone()),
                    ExprKind::Const(at) => {
                        // the one that is named, or the most careful one of this address
                        let same = |f: &&FuncInfo| f.ty.attributes.at == Some(*at as u16);
                        let functions = &self.front.functions;
                        functions
                            .iter()
                            .filter(same)
                            .find(|f| Rc::ptr_eq(&f.ty, &func))
                            .or_else(|| {
                                functions
                                    .iter()
                                    .filter(same)
                                    .max_by_key(|f| f.ty.attributes.firmware)
                            })
                            .map(|f| f.name.clone())
                    },
                    _ => None
                }
            })
            .flatten();

        let mut values = Vec::new();
        if !self.take(")") {
            loop {
                let arg_loc = self.loc();
                let value = self.assignment()?;
                let Some(param) = func.params.get(values.len())
                else {
                    return self.error_at(
                        arg_loc,
                        format!("{} argument(s) expected, not more", func.params.len())
                    );
                };
                values.push(self.convert(value, &param.ty, arg_loc)?);
                if self.take(")") {
                    break;
                }
                self.expect(",")?;
            }
        }
        if values.len() < func.params.len() {
            return self.error_at(
                loc,
                format!(
                    "{} argument(s) expected, {} given",
                    func.params.len(),
                    values.len()
                )
            );
        }
        let places = func.arguments();
        let target = match &direct {
            Some(name) => Target::Func(name.clone()),
            None => {
                if places.iter().any(|p| matches!(p, ArgLoc::Slot(_))) {
                    return self.error_at(
                        loc,
                        "too many arguments for a call by address: they must fit in the registers"
                    );
                }
                Target::Pointer(func.clone())
            }
        };
        // out of the functions, it is replaced by its result
        let mut site = 0;
        if let Some(current) = &mut self.current {
            site = current.calls.len();
            current.calls.push(CallSite {
                target,
                loc,
                in_block: current.bare
            });
        }
        let ret = func.return_location();
        let clobbers = &func.attributes.clobbers;
        let clobbers = (!clobbers.is_empty()).then(|| {
            clobbers
                .iter()
                // only `f` and `af` have no register
                .map(|name| Reg::parse(name).unwrap_or(Reg::A))
                .collect()
        });
        let callee = match (direct, callee.expr.kind) {
            (Some(name), ExprKind::Const(at)) => Callee::At(at as u16, name),
            (Some(name), _) => Callee::Sym(name),
            (None, kind) => {
                let mut expr = Expr {
                    width: Width::W,
                    kind
                };
                if callee.lvalue {
                    expr = load(Width::W, expr);
                }
                Callee::Ptr(Box::new(expr))
            }
        };
        Ok(Value::new(
            func.ret.clone(),
            Expr {
                width: func.ret.width(),
                kind: ExprKind::Call(Box::new(Call {
                    callee,
                    args: values.into_iter().zip(places).collect(),
                    ret,
                    site,
                    clobbers
                }))
            }
        ))
    }
}
