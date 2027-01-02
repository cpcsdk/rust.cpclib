//! Global variables, functions, and the variables of the functions

use super::initialisers::place;
use super::*;

impl Parser<'_> {
    /// `_Static_assert(sizeof map == 512, "two pages");`
    pub(super) fn static_assert(&mut self) -> Result<bool> {
        if !self.take("_Static_assert") && !self.take("static_assert") {
            return Ok(false);
        }
        self.expect("(")?;
        let loc = self.loc();
        let value = self.constant_expression()?;
        let mut message = "this is false".to_owned();
        if self.take(",") {
            if self.peek().kind != Kind::Str {
                return self.error("a message is expected");
            }
            message = String::from_utf8_lossy(&self.string()?).into_owned();
        }
        self.expect(")")?;
        self.expect(";")?;
        if value == 0 {
            return self.error_at(loc, message);
        }
        Ok(true)
    }

    pub(super) fn external_declaration(&mut self) -> Result<()> {
        if self.take(";") || self.static_assert()? {
            return Ok(());
        }
        let token = self.peek().clone();
        if token.kind == Kind::IncludeAsm {
            self.pos += 1;
            if !self.front.asm_files.contains(&token.text) {
                self.front.asm_files.push(token.text.clone());
                read_assembly(
                    Path::new(&*token.text),
                    &mut Vec::new(),
                    &mut self.front.asm_texts
                );
            }
            return Ok(());
        }
        if token.kind == Kind::Asm {
            return self.error("`__asm` belongs to a function; see `#include_asm` for a file");
        }
        let (specifiers, base) = self.specifiers()?;
        if self.take(";") {
            return Ok(());
        }
        let mut first = true;
        loop {
            let loc = self.loc();
            let (name, ty, attributes) = self.declarator(base.clone())?;
            let Some(name) = name
            else {
                return self.error_at(loc, "a name is expected");
            };
            if first && self.is("{") {
                let Type::Func(func) = ty
                else {
                    return self.error("only a function can have a body");
                };
                return self.function_definition(name, func, &specifiers);
            }
            first = false;
            self.declaration(&name, ty, &specifiers, attributes)?;
            if self.take(";") {
                return Ok(());
            }
            if !self.is(",") {
                self.expect(";")?;
            }
            self.pos += 1;
        }
    }

    /// Something declared with a given name, here or in a function
    pub(super) fn declaration(
        &mut self,
        name: &Token,
        ty: Type,
        specifiers: &Specifiers,
        attributes: Attributes
    ) -> Result<()> {
        if specifiers.typedef {
            let ty = match ty {
                Type::Func(func) => {
                    let mut func = (*func).clone();
                    func.attributes.add(&specifiers.attributes);
                    Type::Func(Rc::new(func))
                },
                ty => {
                    self.no_attribute(&specifiers.attributes)?;
                    self.no_attribute(&attributes)?;
                    ty
                }
            };
            return self.bind(name, Entity::Typedef(ty));
        }
        if let Type::Func(func) = ty {
            self.declare_function(name, func, specifiers)?;
            return Ok(());
        }
        let ty = if specifiers.constexpr.is_some() {
            ty.constant()
        }
        else {
            ty
        };
        let mut attributes = attributes;
        attributes.add(&specifiers.attributes);
        let for_functions = Attributes {
            at: None,
            bank: None,
            align: None,
            ..attributes.clone()
        };
        if for_functions != Attributes::default() {
            return self.error_at(name.loc, "this attribute is for functions");
        }
        if ty == Type::Void {
            return self.error_at(name.loc, "a variable cannot be `void`");
        }
        if specifiers.constexpr.is_some() {
            if !self.is("=") {
                return self.error_at(
                    name.loc,
                    "a `constexpr` needs its value. What a `__compile_time` function computes is \
                     `static const`."
                );
            }
            if ty.is_scalar() {
                if attributes != Attributes::default() {
                    return self.error_at(name.loc, "a `constexpr` number is not in the memory");
                }
                return self.constexpr_number(name, ty);
            }
        }
        if self.current.is_some() && !specifiers.is_extern {
            return if specifiers.is_static {
                self.static_local(name, ty, &attributes)
            }
            else if attributes.at.is_some()
                || attributes.bank.is_some()
                || attributes.align.is_some()
            {
                self.error_at(
                    name.loc,
                    "`__at`, `__bank` and `__align` are for global and `static` variables"
                )
            }
            else {
                self.local(name, ty)
            };
        }
        if attributes.at.is_some() && (attributes.bank.is_some() || attributes.align.is_some()) {
            return self.error_at(
                name.loc,
                "`__at` gives its place: `__bank` and `__align` are not for it"
            );
        }
        self.global(name, ty, specifiers, &attributes)
    }

    /// `constexpr u8 width = 80;`
    fn constexpr_number(&mut self, name: &Token, ty: Type) -> Result<()> {
        self.expect("=")?;
        let braces = self.take("{");
        let loc = self.loc();
        let value = self.constant_context(|parser| {
            let value = parser.assignment()?;
            parser.convert(value, &ty, loc)
        })?;
        if braces {
            self.take(",");
            self.expect("}")?;
        }
        let value = self.evaluated(value, loc)?;
        if !matches!(value.kind, ExprKind::Const(_) | ExprKind::Addr(..)) {
            return self.error_at(loc, "a constant is expected");
        }
        self.bind(name, Entity::Number { value, ty })
    }

    pub(super) fn global(
        &mut self,
        name: &Token,
        mut ty: Type,
        specifiers: &Specifiers,
        attributes: &Attributes
    ) -> Result<()> {
        let at = attributes.at;
        // after `static u8 x;`, `extern u8 x;` is the same one
        let known = match self.scopes[0].names.get(&name.text) {
            Some(Entity::Variable { address, .. }) if specifiers.is_extern => {
                match &address.kind {
                    ExprKind::Addr(sym, 0) => Some(sym.clone()),
                    _ => None
                }
            },
            _ => None
        };
        let sym = known.unwrap_or_else(|| self.global_name(&name.text, specifiers.is_static));
        if self.front.function_index.contains_key(&sym) {
            return self.error_at(name.loc, format!("`{}` is already a function", name.text));
        }
        let address = match at {
            Some(at) => constant(Width::W, at as i64),
            None => addr(sym.clone())
        };
        // it is known in its own initialiser
        let bind = |parser: &mut Self, ty: &Type| {
            parser.bind(
                name,
                Entity::Variable {
                    address: address.clone(),
                    ty: ty.clone()
                }
            )
        };
        bind(self, &ty)?;
        let mut cells = None;
        let initialised = self.take("=");
        if initialised {
            if at.is_some() {
                return self.error_at(
                    name.loc,
                    "what is `__at` an address is not written by the compiler: no initial value"
                );
            }
            let (complete, values) = self.constant_initialiser(ty)?;
            ty = complete;
            cells = Some(values);
            bind(self, &ty)?;
        }

        let defined = initialised || !specifiers.is_extern;
        match self.front.globals.get_mut(&sym) {
            Some(known) => {
                let compatible = match (&known.ty, &ty) {
                    (Type::Array(a, None), Type::Array(b, _))
                    | (Type::Array(a, _), Type::Array(b, None)) => a == b,
                    (a, b) => a == b
                };
                if !compatible || known.at != at {
                    let loc = known.loc;
                    return Err(Diagnostic::new(
                        name.loc,
                        format!("`{}` has another type elsewhere", name.text)
                    )
                    .note(loc, "here"));
                }
                if known.initialised && initialised {
                    let loc = known.loc;
                    return Err(Diagnostic::new(
                        name.loc,
                        format!("`{}` already has a value", name.text)
                    )
                    .note(loc, "here"));
                }
                if !matches!(ty, Type::Array(_, None)) {
                    known.ty = ty;
                }
                if let (Some(a), Some(b)) = (known.bank, attributes.bank)
                    && a != b
                {
                    let loc = known.loc;
                    return Err(Diagnostic::new(
                        name.loc,
                        format!("`{}` is in another bank elsewhere", name.text)
                    )
                    .note(loc, "here"));
                }
                known.bank = known.bank.or(attributes.bank);
                known.align = known.align.max(attributes.align);
                known.defined |= defined;
                if initialised {
                    known.initialised = true;
                    known.cells = cells;
                }
            },
            None => {
                self.front.globals.insert(
                    sym.clone(),
                    Global {
                        c_name: name.text.clone(),
                        loc: name.loc,
                        ty,
                        at,
                        bank: attributes.bank,
                        align: attributes.align,
                        defined,
                        initialised,
                        cells
                    }
                );
                self.front.global_order.push(sym.clone());
            }
        }
        // another declaration may have said more
        let ty = self.front.globals[&sym].ty.clone();
        bind(self, &ty)
    }

    fn declare_function(
        &mut self,
        name: &Token,
        func: Rc<FuncType>,
        specifiers: &Specifiers
    ) -> Result<usize> {
        let mut func = (*func).clone();
        func.attributes.add(&specifiers.attributes);
        if func.attributes.align.is_some() {
            return self.error_at(name.loc, "`__align` is for variables");
        }
        if func.attributes.interrupt {
            if !func.params.is_empty() || func.ret != Type::Void {
                return self.error_at(
                    name.loc,
                    "an `__interrupt` function has no argument and no result"
                );
            }
            if func.attributes.bank.is_some() {
                return self.error_at(
                    name.loc,
                    "an `__interrupt` function cannot be in a bank: another one may be there when \
                     it is called"
                );
            }
            // the firmware has its own
            func.attributes.bare = true;
        }
        if func.attributes.bank.is_some() && &*name.text == "main" {
            return self.error_at(name.loc, "`main` cannot be in a bank");
        }
        if func.attributes.compile_time && !(func.params.is_empty() && func.ret == Type::Void) {
            return self.error_at(
                name.loc,
                "a `__compile_time` function has no argument and no result: it writes in global \
                 variables"
            );
        }
        if func.attributes.firmware && func.attributes.bare {
            return self.error_at(name.loc, "it cannot be both `__firmware` and `__bare`");
        }
        // a `static` function may have been declared before
        let known = match self.lookup(&name.text) {
            Some(Entity::Function(sym)) => Some(sym.clone()),
            _ => None
        };
        let sym = known.unwrap_or_else(|| self.global_name(&name.text, specifiers.is_static));
        if self.front.globals.contains_key(&sym) {
            return self.error_at(name.loc, format!("`{}` is already a variable", name.text));
        }
        self.bind(name, Entity::Function(sym.clone()))?;
        if let Some(i) = self.front.function_index.get(&sym).copied() {
            let info = &mut self.front.functions[i];
            if *info.ty != func {
                let loc = info.loc;
                return Err(Diagnostic::new(
                    name.loc,
                    format!("`{}` has another type elsewhere", name.text)
                )
                .note(loc, "here"));
            }
            // the attributes add up
            let known = &info.ty.attributes;
            let new = &mut func.attributes;
            if let (Some(a), Some(b)) = (known.bank, new.bank)
                && a != b
            {
                let loc = info.loc;
                return Err(Diagnostic::new(
                    name.loc,
                    format!("`{}` is in another bank elsewhere", name.text)
                )
                .note(loc, "here"));
            }
            new.add(known);
            if new.firmware && new.bare {
                let loc = info.loc;
                return Err(Diagnostic::new(
                    name.loc,
                    "it cannot be both `__firmware` and `__bare`"
                )
                .note(loc, "here"));
            }
            info.ty = Rc::new(func);
            return Ok(i);
        }
        let i = self.front.functions.len();
        self.front.functions.push(FuncInfo {
            name: sym.clone(),
            c_name: name.text.clone(),
            loc: name.loc,
            ty: Rc::new(func),
            body: None,
            calls: Vec::new(),
            block: None,
            address_used: false,
            shared: false
        });
        self.front.function_index.insert(sym, i);
        Ok(i)
    }

    fn function_definition(
        &mut self,
        name: Token,
        func: Rc<FuncType>,
        specifiers: &Specifiers
    ) -> Result<()> {
        let i = self.declare_function(&name, func.clone(), specifiers)?;
        let info = &self.front.functions[i];
        if info.body.is_some() {
            return Err(
                Diagnostic::new(name.loc, format!("`{}` is already defined", name.text))
                    .note(info.loc, "here")
            );
        }
        let (sym, full) = (info.name.clone(), info.ty.clone());
        if full.attributes.at.is_some() || full.attributes.returns.is_some() {
            return self.error_at(
                name.loc,
                "`__at` and `__returns` are for the functions written in assembly"
            );
        }
        self.current = Some(Current {
            name: sym.clone(),
            compile_time: full.attributes.compile_time,
            ret: func.ret.clone(),
            body: Vec::new(),
            locals: Vec::new(),
            nb_labels: 0,
            loops: Vec::new(),
            switches: Vec::new(),
            labels: HashMap::new(),
            calls: Vec::new(),
            block: 0,
            blocks: Vec::new(),
            bare: false,
            turn: None,
            first_block: None,
            temporaries: 0,
            nb_statics: 0
        });
        self.scopes.push(Scope::default());
        let mut params = Vec::new();
        for (index, (param, arg)) in func.params.iter().zip(func.arguments()).enumerate() {
            let Some(param_name) = &param.name
            else {
                return self.error_at(name.loc, "an argument has no name");
            };
            let width = param.ty.width();
            let size = self.size_of(&param.ty, name.loc)?;
            let var = match arg {
                ArgLoc::Reg(_) => self.new_local(param_name, size, param.ty.is_volatile()),
                ArgLoc::Slot(_) => {
                    let var = slot_name(&sym, index);
                    self.cur().locals.push(Local {
                        sym: var.clone(),
                        size,
                        volatile: param.ty.is_volatile()
                    });
                    var
                }
            };
            let token = Token {
                text: param_name.clone(),
                ..name.clone()
            };
            self.bind(
                &token,
                Entity::Variable {
                    address: addr(var.clone()),
                    ty: param.ty.clone()
                }
            )?;
            params.push(Param { arg, var, width });
        }
        self.expect("{")?;
        self.block_items()?;
        self.scopes.pop();

        let current = self.current.take().unwrap();
        for (label_name, label) in &current.labels {
            if !label.defined {
                return self.error_at(
                    label.loc,
                    format!("the label `{label_name}` does not exist")
                );
            }
        }
        let info = &mut self.front.functions[i];
        info.loc = name.loc;
        info.calls = current.calls;
        info.block = current.first_block;
        info.body = Some(Function {
            name: sym,
            c_name: name.text,
            loc: name.loc,
            params,
            locals: current.locals,
            body: current.body,
            nb_labels: current.nb_labels,
            ret: (func.ret != Type::Void).then(|| func.ret.width()),
            bare: full.attributes.bare,
            reenters: Vec::new(),
            reenters_by_pointer: false,
            // both are known once the whole program is
            bank: None,
            interrupt: None,
            nops: full.attributes.nops
        });
        Ok(())
    }

    pub(super) fn local(&mut self, name: &Token, ty: Type) -> Result<()> {
        // `int a[] = {...}`: the size is the one of the value
        let unknown = matches!(ty, Type::Array(_, None));
        if unknown && !self.is("=") {
            return self.error_at(name.loc, "the size of this array is not known");
        }
        let size = if unknown {
            0
        }
        else {
            self.size_of(&ty, name.loc)?
        };
        let sym = self.new_local(&name.text, size, ty.is_volatile());
        let entity = |ty: &Type| {
            Entity::Variable {
                address: addr(sym.clone()),
                ty: ty.clone()
            }
        };
        self.bind(name, entity(&ty))?;
        if !self.take("=") {
            return Ok(());
        }
        if matches!(ty.plain(), Type::Struct(_)) && !self.is("{") {
            let loc = self.loc();
            let value = self.assignment()?;
            let from = self.struct_value(value, &ty, loc)?;
            self.emit(Stmt::Expr(copy(addr(sym), from, size)));
            self.cur().temporaries = 0;
            return Ok(());
        }
        if ty.is_scalar() {
            let braces = self.take("{");
            let loc = self.loc();
            let value = self.assignment()?;
            if braces {
                self.take(",");
                self.expect("}")?;
            }
            let value = self.convert(value, &ty, loc)?;
            self.emit(Stmt::Expr(assign(addr(sym), value)));
            self.cur().temporaries = 0;
            return Ok(());
        }

        // the constants are copied, and the rest is computed
        let mut elements = Vec::new();
        let ty = self.initialiser(ty, &mut elements)?;
        let size = self.size_of(&ty, name.loc)?;
        let current = self.cur();
        current
            .locals
            .iter_mut()
            .find(|l| l.sym == sym)
            .unwrap()
            .size = size;
        if unknown {
            self.scope().names.insert(name.text.clone(), entity(&ty));
        }
        let mut cells = vec![Cell::Byte(0); size as usize];
        let mut computed = Vec::new();
        for (offset, value) in elements {
            // the last one counts when a designator gives two values to an element
            computed.retain(|(other, _)| *other != offset);
            if !place(&mut cells, offset, &value) {
                computed.push((offset, value));
            }
        }
        let current = self.cur();
        current.nb_statics += 1;
        let from = format!("{}__init{}", current.name, current.nb_statics);
        let from = self.front.assembly_name(from);
        self.front.data.push(Data {
            sym: from.clone(),
            c_name: None,
            cells: Some(cells),
            size,
            constant: true,
            align: None,
            bank: None
        });
        self.emit(Stmt::Copy {
            to: sym.clone(),
            from,
            len: size
        });
        for (offset, value) in computed {
            let address = bin(
                BinOp::Add,
                addr(sym.clone()),
                constant(Width::W, offset as i64)
            );
            self.emit(Stmt::Expr(assign(address, value)));
        }
        self.cur().temporaries = 0;
        Ok(())
    }

    fn static_local(&mut self, name: &Token, mut ty: Type, attributes: &Attributes) -> Result<()> {
        if attributes.at.is_some() {
            return self.error_at(name.loc, "`__at` is for global variables");
        }
        let current = self.cur();
        current.nb_statics += 1;
        let sym = format!("{}__{}_{}", current.name, name.text, current.nb_statics);
        let sym = self.front.assembly_name(sym);
        // it is known in its own initialiser
        let entity = |ty: &Type| {
            Entity::Variable {
                address: addr(sym.clone()),
                ty: ty.clone()
            }
        };
        self.bind(name, entity(&ty))?;
        let cells = if self.take("=") {
            let (complete, cells) = self.constant_initialiser(ty)?;
            ty = complete;
            Some(cells)
        }
        else {
            None
        };
        let size = self.size_of(&ty, name.loc)?;
        self.bind(name, entity(&ty))?;
        self.front.data.push(Data {
            sym,
            c_name: Some(name.text.clone()),
            cells,
            size,
            constant: ty.never_changes(),
            align: attributes.align,
            bank: attributes.bank
        });
        Ok(())
    }
}
