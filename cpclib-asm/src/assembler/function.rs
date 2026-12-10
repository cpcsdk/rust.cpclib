use std::borrow::Borrow;
use std::collections::HashMap;
use std::fmt::{self, Debug, Display, Formatter};
use std::ops::Deref;
use std::sync::{LazyLock, RwLock};

use cpclib_common::itertools::Itertools;
use cpclib_tokens::{
    CrunchType, Expr, ExprResult, ExpressionTypeError, ListingElement, TestKindElement,
    ToSimpleToken, Token
};
use either::Either;

use super::list::{
    list_argsort, list_get, list_len, list_push, list_sort, list_sublist, list_sublist_by_range,
    range_step_by, string_format, string_from_list, string_new, string_push
};
use super::matrix::{
    matrix_col, matrix_get, matrix_height, matrix_row, matrix_set_col, matrix_set_row, matrix_width
};
use super::processed_token::ProcessedToken;
use super::{Env, file};
use crate::assembler::list::{list_new, list_set};
use crate::assembler::matrix::{matrix_new, matrix_set};
use crate::error::{AssemblerError, ExpressionError};
use crate::implementation::expression::ExprEvaluationExt;
use crate::list::{
    list_extend, list_filter, list_fold, list_map, list_position_predicate, list_position_value,
    list_reverse, list_split_by_value, string_filter, string_get, string_len, string_map,
    string_upper_case
};
use crate::matrix::matrix_from_list;
use crate::preamble::{LocatedExpr, LocatedToken, LocatedTokenInner, MayHaveSpan, ParsingState};
use crate::section::*;
use crate::{Compressor, Visited, maths};

/// Number of NOPs (the CPC time unit) taken by the code assembled from `start` (included) to `stop` (excluded):
/// the bytes are disassembled and the duration of each instruction is summed.
/// Like `Token::estimated_duration`, the result is an estimation for conditional instructions.
fn countnops(
    start: &ExprResult,
    stop: &ExprResult,
    env: &Env
) -> Result<ExprResult, Box<AssemblerError>> {
    use crate::implementation::listing::ListingExt;

    let start = start.int_value()?;
    let stop = stop.int_value()?;
    if !(0..=0xFFFF).contains(&start) || !(0..=0xFFFF).contains(&stop) || stop < start {
        return Err(Box::new(AssemblerError::AssemblingError {
            msg: format!("countnops: invalid range 0x{start:X}..0x{stop:X}")
        }));
    }

    let bytes = env.get_memory(start as u16, (stop - start) as u16);
    let duration = crate::disass::disassemble(&bytes).estimated_duration()?;
    Ok(ExprResult::from(duration as i32))
}

/// Like `countnops`, but every instruction having several durations takes its longest one:
/// a conditional `JR`, `RET`, `CALL` or a `DJNZ` is counted as taken. The result is then an
/// upper bound of the duration of any path that executes each instruction of the range at most
/// once (code without loop); `LDIR`-like repeated instructions are counted for one byte (their
/// last iteration).
fn countnops_max(
    start: &ExprResult,
    stop: &ExprResult,
    env: &Env
) -> Result<ExprResult, Box<AssemblerError>> {
    use cpclib_tokens::{DataAccessElem, Mnemonic};

    use crate::implementation::tokens::TokenExt;

    let start = start.int_value()?;
    let stop = stop.int_value()?;
    if !(0..=0xFFFF).contains(&start) || !(0..=0xFFFF).contains(&stop) || stop < start {
        return Err(Box::new(AssemblerError::AssemblingError {
            msg: format!("countnops_max: invalid range 0x{start:X}..0x{stop:X}")
        }));
    }

    let bytes = env.get_memory(start as u16, (stop - start) as u16);
    let mut duration = 0;
    for token in crate::disass::disassemble(&bytes).listing().iter() {
        duration += token.estimated_duration()?;
        if let Token::OpCode(mnemonic, arg1, ..) = token {
            let conditional = arg1.as_ref().is_some_and(|arg| arg.is_flag_test());
            // what a taken branch adds to the duration `estimated_duration` reports
            duration += match mnemonic {
                Mnemonic::Jr if conditional => 1,
                Mnemonic::Ret | Mnemonic::Call if conditional => 2,
                Mnemonic::Djnz => 1,
                _ => 0
            };
        }
    }
    Ok(ExprResult::from(duration as i32))
}

/// Returns the expression of the RETURN directive
pub trait ReturnExpr {
    type Expr: ExprEvaluationExt;
    fn return_expr(&self) -> Option<&Self::Expr>;
}

impl ReturnExpr for Token {
    type Expr = Expr;

    fn return_expr(&self) -> Option<&Self::Expr> {
        match self {
            Token::Return(exp) => Some(exp),
            _ => None
        }
    }
}

impl ReturnExpr for LocatedToken {
    type Expr = LocatedExpr;

    fn return_expr(&self) -> Option<&Self::Expr> {
        match self.deref() {
            LocatedTokenInner::Return(e) => Some(e),
            _ => None
        }
    }
}

#[derive(Debug)]
pub struct AnyFunction<'token, T: ListingElement + Visited + ToSimpleToken + Sync + MayHaveSpan>
where
    <T as cpclib_tokens::ListingElement>::Expr: ExprEvaluationExt + Sync,
    <<T as cpclib_tokens::ListingElement>::TestKind as TestKindElement>::Expr: ExprEvaluationExt,
    ProcessedToken<'token, T>: FunctionBuilder
{
    name: Box<str>,
    args: Box<[Box<str>]>,
    inner: RwLock<Vec<ProcessedToken<'token, T>>>
}

impl<'token, T: ListingElement + Visited + ToSimpleToken + Sync + MayHaveSpan> Clone
    for AnyFunction<'token, T>
where
    <T as cpclib_tokens::ListingElement>::Expr: ExprEvaluationExt + Sync,
    <<T as cpclib_tokens::ListingElement>::TestKind as TestKindElement>::Expr: ExprEvaluationExt,
    ProcessedToken<'token, T>: FunctionBuilder
{
    // `Function` derives `Clone` (its callers only ever clone it through an
    // `Arc<Function>`, which bumps the refcount without calling this), so
    // this impl exists solely to satisfy that derive's bound and is never
    // actually invoked; `inner` (`ProcessedToken`) has no real clone story.
    #[allow(unreachable_code)]
    fn clone(&self) -> Self {
        Self {
            name: self.name.clone(),
            args: self.args.clone(),
            #[allow(unused)]
            inner: todo!()
        }
    }
}

impl<'token, T: ListingElement + Visited + ToSimpleToken + Sync + MayHaveSpan> PartialEq
    for AnyFunction<'token, T>
where
    <T as cpclib_tokens::ListingElement>::Expr: ExprEvaluationExt + Sync,
    <<T as cpclib_tokens::ListingElement>::TestKind as TestKindElement>::Expr: ExprEvaluationExt,
    ProcessedToken<'token, T>: FunctionBuilder
{
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name && self.args == other.args
    }
}

impl<'token, T: ListingElement + Visited + ToSimpleToken + Sync + MayHaveSpan> Eq
    for AnyFunction<'token, T>
where
    <T as cpclib_tokens::ListingElement>::Expr: ExprEvaluationExt + Sync,
    <<T as cpclib_tokens::ListingElement>::TestKind as TestKindElement>::Expr: ExprEvaluationExt,
    ProcessedToken<'token, T>: FunctionBuilder
{
}

impl<'token, T: ListingElement + Visited + ToSimpleToken + Sync + MayHaveSpan>
    AnyFunction<'token, T>
where
    <T as cpclib_tokens::ListingElement>::Expr: ExprEvaluationExt + Sync,
    <<T as cpclib_tokens::ListingElement>::TestKind as TestKindElement>::Expr: ExprEvaluationExt,
    ProcessedToken<'token, T>: FunctionBuilder
{
    fn new<S1: AsRef<str>, S2: Borrow<str>>(
        name: S1,
        args: &[S2],
        inner: Vec<ProcessedToken<'token, T>>
    ) -> Self {
        AnyFunction {
            name: name.as_ref().into(),
            args: args
                .iter()
                .map(|s| s.borrow().into())
                .collect::<Vec<Box<str>>>()
                .into_boxed_slice(),
            inner: inner.into()
        }
    }
}

impl<'token, T: ListingElement + Visited + ToSimpleToken + Sync + ReturnExpr + MayHaveSpan>
    AnyFunction<'token, T>
where
    <T as cpclib_tokens::ListingElement>::Expr: ExprEvaluationExt + Sync,
    <<T as cpclib_tokens::ListingElement>::TestKind as TestKindElement>::Expr: ExprEvaluationExt,
    ProcessedToken<'token, T>: FunctionBuilder + Clone
{
    pub fn eval<E: AsRef<ExprResult> + Clone>(
        &self,
        env: &mut Env,
        params: &[E]
    ) -> Result<ExprResult, Box<AssemblerError>> {
        if self.args.len() != params.len() {
            return Err(Box::new(
                AssemblerError::FunctionWithWrongNumberOfArguments(
                    self.name.to_string(),
                    Either::Left(self.args.len()),
                    params.len()
                )
            ));
        }

        let true_eval = move |env: &mut Env| {
            // set the parameters
            for param in self.args.iter().zip(params.iter()) {
                // TODO modify the code according to the value
                env.add_function_parameter_to_symbols_table(
                    format!("{{{}}}", param.0),
                    param.1.as_ref().clone()
                )
                .unwrap();
            }

            let inner = self.inner.read().unwrap();
            let mut inner = inner.iter().cloned().collect_vec(); // BUG: memory issue in case of error generated
            for token in inner.iter_mut() {
                token
                    .visited(env)
                    .map_err(|e| AssemblerError::FunctionError(self.name.to_string(), e))?;

                if let Some(return_value) = env.return_value.take() {
                    return Ok(return_value);
                }

                // if env.return_value.is_some() {
                // let extra_print = &env.active_page_info().print_commands()
                // [init_env.active_page_info().print_commands().len()..];
                // let extra_assert = &env.active_page_info().failed_assert_commands()
                // [init_env.active_page_info().failed_assert_commands().len()..];
                //
                // init_env
                // .extra_print_from_function
                // .write()
                // .unwrap()
                // .extend_from_slice(extra_print);
                // init_env
                // .extra_failed_assert_from_function
                // .write()
                // .unwrap()
                // .extend_from_slice(extra_assert);
                //
                // return Ok(env.return_value.take().unwrap());
                // }
            }

            Err(Box::new(AssemblerError::FunctionWithoutReturn(
                self.name.to_string()
            )))
        };

        env.symbols_mut().enter_function();
        let res = true_eval(env);
        env.symbols_mut().leave_function();
        res
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Function {
    Located(AnyFunction<'static, LocatedToken>), // Here we cheat, it should not be 'static ...
    Standard(AnyFunction<'static, Token>),
    HardCoded(HardCodedFunction)
}

static HARD_CODED_FUNCTIONS: LazyLock<HashMap<&'static str, Function>> = LazyLock::new(|| {
    velcro::hash_map! {
        "mode0_byte_to_pen_at": Function::HardCoded(HardCodedFunction::Mode0ByteToPenAt),
        "mode1_byte_to_pen_at": Function::HardCoded(HardCodedFunction::Mode1ByteToPenAt),
        "mode2_byte_to_pen_at": Function::HardCoded(HardCodedFunction::Mode2ByteToPenAt),

        "pen_at_mode0_byte": Function::HardCoded(HardCodedFunction::PenAtToMode0Byte),
        "pen_at_mode1_byte":Function::HardCoded(HardCodedFunction::PenAtToMode1Byte),
        "pen_at_mode2_byte": Function::HardCoded(HardCodedFunction::PenAtToMode2Byte),
        "pens_to_mode0_byte": Function::HardCoded(HardCodedFunction::PensToMode0Byte),
        "pens_to_mode1_byte": Function::HardCoded(HardCodedFunction::PensToMode1Byte),
        "pens_to_mode2_byte": Function::HardCoded(HardCodedFunction::PensToMode2Byte),

        "list_new": Function::HardCoded(HardCodedFunction::ListNew),
        "list_get": Function::HardCoded(HardCodedFunction::ListGet),
        "list_set": Function::HardCoded(HardCodedFunction::ListSet),
        "list_len": Function::HardCoded(HardCodedFunction::ListLen),
        "list_sublist": Function::HardCoded(HardCodedFunction::ListSublist),
        "list_sort": Function::HardCoded(HardCodedFunction::ListSort),
        "list_argsort": Function::HardCoded(HardCodedFunction::ListArgsort),
        "list_reverse": Function::HardCoded(HardCodedFunction::ListReverse),
        "list_push": Function::HardCoded(HardCodedFunction::ListPush),
        "list_extend": Function::HardCoded(HardCodedFunction::ListExtend),
        "list_filter": Function::HardCoded(HardCodedFunction::ListFilter),
        "list_map": Function::HardCoded(HardCodedFunction::ListMap),
        "list_fold": Function::HardCoded(HardCodedFunction::ListFold),
        "list_position_predicate": Function::HardCoded(HardCodedFunction::ListPositionPredicate),
        "list_position_value": Function::HardCoded(HardCodedFunction::ListPositionValue),
        "list_split_by_value": Function::HardCoded(HardCodedFunction::ListSplitByValue),
        "range_step_by": Function::HardCoded(HardCodedFunction::RangeStepBy),

        "string_new": Function::HardCoded(HardCodedFunction::StringNew),
        "string_push": Function::HardCoded(HardCodedFunction::StringPush),
        "string_concat": Function::HardCoded(HardCodedFunction::StringConcat),
        "string_from_list": Function::HardCoded(HardCodedFunction::StringFromList),
        "string_format": Function::HardCoded(HardCodedFunction::StringFormat),
        "string_len": Function::HardCoded(HardCodedFunction::StringLen),
        "string_get": Function::HardCoded(HardCodedFunction::StringGet),
        "string_map": Function::HardCoded(HardCodedFunction::StringMap),
        "string_filter": Function::HardCoded(HardCodedFunction::StringFilter),
        "string_uppercase": Function::HardCoded(HardCodedFunction::StringUpperCase),


        "assemble": Function::HardCoded(HardCodedFunction::Assemble),

        "matrix_new": Function::HardCoded(HardCodedFunction::MatrixNew),
        "matrix_set": Function::HardCoded(HardCodedFunction::MatrixSet),
        "matrix_get": Function::HardCoded(HardCodedFunction::MatrixGet),
        "matrix_col": Function::HardCoded(HardCodedFunction::MatrixCol),
        "matrix_row": Function::HardCoded(HardCodedFunction::MatrixRow),
        "matrix_set_row": Function::HardCoded(HardCodedFunction::MatrixSetRow),
        "matrix_set_col": Function::HardCoded(HardCodedFunction::MatrixSetCol),
        "matrix_width": Function::HardCoded(HardCodedFunction::MatrixWidth),
        "matrix_height": Function::HardCoded(HardCodedFunction::MatrixHeight),

        "load": Function::HardCoded(HardCodedFunction::Load),
        "load_utf8": Function::HardCoded(HardCodedFunction::LoadUtf8),

        "countnops": Function::HardCoded(HardCodedFunction::CountNops),
        "countnops_max": Function::HardCoded(HardCodedFunction::CountNopsMax),
        "sizeof": Function::HardCoded(HardCodedFunction::SizeOf),
        "section_start": Function::HardCoded(HardCodedFunction::SectionStart),
        "section_stop": Function::HardCoded(HardCodedFunction::SectionStop),
        "section_length": Function::HardCoded(HardCodedFunction::SectionLength),
        "section_used": Function::HardCoded(HardCodedFunction::SectionUsed),
        "section_mmr": Function::HardCoded(HardCodedFunction::SectionMmr),

        "binary_transform": Function::HardCoded(HardCodedFunction::BinaryTransform),

        "<": Function::HardCoded(HardCodedFunction::UnaryFunction(UnaryFunction::Low)),
        ">": Function::HardCoded(HardCodedFunction::UnaryFunction(UnaryFunction::High)),
        "abs": Function::HardCoded(HardCodedFunction::UnaryFunction(UnaryFunction::Abs)),
        "acos": Function::HardCoded(HardCodedFunction::UnaryFunction(UnaryFunction::ACos)),
        "asin": Function::HardCoded(HardCodedFunction::UnaryFunction(UnaryFunction::ASin)),
        "ceil": Function::HardCoded(HardCodedFunction::UnaryFunction(UnaryFunction::Ceil)),
        "char": Function::HardCoded(HardCodedFunction::UnaryFunction(UnaryFunction::Char)),
        "cos": Function::HardCoded(HardCodedFunction::UnaryFunction(UnaryFunction::Cos)),
        "exp": Function::HardCoded(HardCodedFunction::UnaryFunction(UnaryFunction::Exp)),
        "floor": Function::HardCoded(HardCodedFunction::UnaryFunction(UnaryFunction::Floor)),
        "frac": Function::HardCoded(HardCodedFunction::UnaryFunction(UnaryFunction::Frac)),
        "hi": Function::HardCoded(HardCodedFunction::UnaryFunction(UnaryFunction::High)),
        ">": Function::HardCoded(HardCodedFunction::UnaryFunction(UnaryFunction::High)),
        "high": Function::HardCoded(HardCodedFunction::UnaryFunction(UnaryFunction::High)),
        "int": Function::HardCoded(HardCodedFunction::UnaryFunction(UnaryFunction::Int)),
        "ln": Function::HardCoded(HardCodedFunction::UnaryFunction(UnaryFunction::Ln)),
        "lo": Function::HardCoded(HardCodedFunction::UnaryFunction(UnaryFunction::Low)),
        "log10": Function::HardCoded(HardCodedFunction::UnaryFunction(UnaryFunction::Log10)),
        "low": Function::HardCoded(HardCodedFunction::UnaryFunction(UnaryFunction::Low)),
        "<": Function::HardCoded(HardCodedFunction::UnaryFunction(UnaryFunction::Low)),
        "memory": Function::HardCoded(HardCodedFunction::UnaryFunction(UnaryFunction::Peek)),
        "peek": Function::HardCoded(HardCodedFunction::UnaryFunction(UnaryFunction::Peek)),
        "sin": Function::HardCoded(HardCodedFunction::UnaryFunction(UnaryFunction::Sin)),
        "sqrt": Function::HardCoded(HardCodedFunction::UnaryFunction(UnaryFunction::Sqrt)),
        "fmod": Function::HardCoded(HardCodedFunction::BinaryFunction(BinaryFunction::Fmod)),
        "atan2": Function::HardCoded(HardCodedFunction::BinaryFunction(BinaryFunction::Atan2)),
        "hypot": Function::HardCoded(HardCodedFunction::BinaryFunction(BinaryFunction::Hypot)),
        "ldexp": Function::HardCoded(HardCodedFunction::BinaryFunction(BinaryFunction::Ldexp)),
        "fdim": Function::HardCoded(HardCodedFunction::BinaryFunction(BinaryFunction::Fdim)),
        "fstep": Function::HardCoded(HardCodedFunction::BinaryFunction(BinaryFunction::Fstep)),
        "fmax": Function::HardCoded(HardCodedFunction::BinaryFunction(BinaryFunction::Fmax)),
        "fmin": Function::HardCoded(HardCodedFunction::BinaryFunction(BinaryFunction::Fmin)),
        "clamp": Function::HardCoded(HardCodedFunction::Clamp),
        "isgreater": Function::HardCoded(HardCodedFunction::BinaryFunction(BinaryFunction::IsGreater)),
        "isless": Function::HardCoded(HardCodedFunction::BinaryFunction(BinaryFunction::IsLess)),
        "fremain": Function::HardCoded(HardCodedFunction::BinaryFunction(BinaryFunction::Fremain)),
    "max": Function::HardCoded(HardCodedFunction::Max),
    "min": Function::HardCoded(HardCodedFunction::Min),
    "pow": Function::HardCoded(HardCodedFunction::BinaryFunction(BinaryFunction::Pow)),
    }
});

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HardCodedFunction {
    Min,
    Max,
    Clamp,
    Mode0ByteToPenAt,
    Mode1ByteToPenAt,
    Mode2ByteToPenAt,

    PenAtToMode0Byte,
    PenAtToMode1Byte,
    PenAtToMode2Byte,

    PensToMode0Byte,
    PensToMode1Byte,
    PensToMode2Byte,

    ListNew,
    ListSet,
    ListGet,
    ListSublist,
    ListLen,
    RangeStepBy,
    ListPush,
    ListExtend,
    ListSort,
    ListArgsort,
    ListReverse,
    ListFilter,
    ListMap,
    ListFold,
    ListPositionPredicate,
    ListPositionValue,
    ListSplitByValue,

    MatrixNew,
    MatrixSet,
    MatrixGet,
    MatrixCol,
    MatrixRow,
    MatrixSetRow,
    MatrixSetCol,
    MatrixWidth,
    MatrixHeight,

    CountNops,
    CountNopsMax,
    SizeOf,
    SectionStart,
    SectionStop,
    SectionLength,
    SectionUsed,
    SectionMmr,

    StringNew,
    StringPush,
    StringConcat,
    StringFromList,
    StringFormat,
    StringLen,
    StringGet,
    StringMap,
    StringFilter,
    StringUpperCase,

    Load, // Load a binary file
    LoadUtf8, // Load a UTF-8 text file
    Assemble,

    BinaryTransform,

    UnaryFunction(UnaryFunction),
    BinaryFunction(BinaryFunction)
}

/// Represent a function with one argument
#[derive(Debug, PartialEq, Eq, Clone, Copy, Hash)]
pub enum UnaryFunction {
    Abs,
    ACos,
    ASin,
    Ceil,
    Char,
    Cos,
    Exp,
    Floor,
    Frac,
    High,
    Int,
    Ln,
    Log10,
    Low,
    Peek,
    Sin,
    Sqrt
}

impl Display for UnaryFunction {
    fn fmt(&self, format: &mut Formatter<'_>) -> fmt::Result {
        //    panic!();
        let repr = match self {
            UnaryFunction::High => "high",
            UnaryFunction::Low => "low",
            UnaryFunction::Peek => "peek",
            UnaryFunction::Floor => "floor",
            UnaryFunction::Ceil => "ceil",
            UnaryFunction::Frac => "frac",
            UnaryFunction::Int => "int",
            UnaryFunction::Char => "char",
            UnaryFunction::Sin => "sin",
            UnaryFunction::Cos => "cos",
            UnaryFunction::ASin => "asin",
            UnaryFunction::ACos => "acos",
            UnaryFunction::Abs => "abs",
            UnaryFunction::Ln => "ln",
            UnaryFunction::Log10 => "log10",
            UnaryFunction::Exp => "exp",
            UnaryFunction::Sqrt => "sqrt"
        };
        write!(format, "{repr}")
    }
}

/// Function with two arguments
#[derive(Debug, PartialEq, Eq, Clone, Copy, Hash)]
pub enum BinaryFunction {
    Pow,
    Fmod,
    Atan2,
    Hypot,
    Ldexp,
    Fdim,
    Fstep,
    Fmax,
    Fmin,
    IsGreater,
    IsLess,
    Fremain
}

impl Display for BinaryFunction {
    fn fmt(&self, format: &mut Formatter<'_>) -> fmt::Result {
        let repr = match self {
            BinaryFunction::Pow => "pow",
            BinaryFunction::Fmod => "fmod",
            BinaryFunction::Atan2 => "atan2",
            BinaryFunction::Hypot => "hypot",
            BinaryFunction::Ldexp => "ldexp",
            BinaryFunction::Fdim => "fdim",
            BinaryFunction::Fstep => "fstep",
            BinaryFunction::Fmax => "fmax",
            BinaryFunction::Fmin => "fmin",
            BinaryFunction::IsGreater => "isgreater",
            BinaryFunction::IsLess => "isless",
            BinaryFunction::Fremain => "fremain"
        };
        write!(format, "{repr}")
    }
}

pub enum ExpectedNbArgs {
    Unknown,
    Fixed(usize),   // can be 0
    AtLeast(usize), // at least n arguments
    Variable(&'static [usize])
}

impl ExpectedNbArgs {
    /// Validate the number of arguments providated to a function
    pub fn validate(&self, nb_args: usize, func_name: &str) -> Result<(), Box<AssemblerError>> {
        match self {
            ExpectedNbArgs::Unknown => Ok(()),
            ExpectedNbArgs::Fixed(expected) => {
                if *expected != nb_args {
                    Err(Box::new(
                        AssemblerError::FunctionWithWrongNumberOfArguments(
                            func_name.into(),
                            Either::Left(*expected),
                            nb_args
                        )
                    ))
                }
                else {
                    Ok(())
                }
            },
            ExpectedNbArgs::Variable(expected) => {
                if expected.contains(&nb_args) {
                    Ok(())
                }
                else {
                    Err(Box::new(
                        AssemblerError::FunctionWithWrongNumberOfArguments(
                            func_name.into(),
                            Either::Right(*expected),
                            nb_args
                        )
                    ))
                }
            },
            ExpectedNbArgs::AtLeast(min) => {
                if nb_args >= *min {
                    Ok(())
                }
                else {
                    Err(Box::new(
                        AssemblerError::FunctionWithWrongNumberOfArguments(
                            func_name.into(),
                            Either::Left(*min),
                            nb_args
                        )
                    ))
                }
            },
        }
    }
}

impl HardCodedFunction {
    pub fn expected_nb_args(&self) -> ExpectedNbArgs {
        match self {
            // The template alone (no placeholders) is a legitimate call.
            HardCodedFunction::Assemble => ExpectedNbArgs::Fixed(1),
            HardCodedFunction::BinaryFunction(_) => ExpectedNbArgs::Fixed(2),
            HardCodedFunction::BinaryTransform => ExpectedNbArgs::Fixed(2),
            HardCodedFunction::Clamp => ExpectedNbArgs::Fixed(3),
            HardCodedFunction::ListArgsort => ExpectedNbArgs::Fixed(1),
            HardCodedFunction::ListExtend => ExpectedNbArgs::Fixed(2),
            HardCodedFunction::ListFilter => ExpectedNbArgs::Fixed(2),
            HardCodedFunction::ListFold => ExpectedNbArgs::Fixed(3),
            HardCodedFunction::ListGet => ExpectedNbArgs::Fixed(2),
            HardCodedFunction::ListLen => ExpectedNbArgs::Fixed(1),
            HardCodedFunction::RangeStepBy => ExpectedNbArgs::Fixed(2),
            HardCodedFunction::ListMap => ExpectedNbArgs::Fixed(2),
            HardCodedFunction::ListNew => ExpectedNbArgs::Fixed(2),
            HardCodedFunction::ListPositionPredicate => ExpectedNbArgs::Fixed(2),
            HardCodedFunction::ListPositionValue => ExpectedNbArgs::Fixed(2),
            HardCodedFunction::ListPush => ExpectedNbArgs::Fixed(2),
            HardCodedFunction::ListReverse => ExpectedNbArgs::Fixed(1),
            HardCodedFunction::ListSet => ExpectedNbArgs::Fixed(3),
            HardCodedFunction::ListSort => ExpectedNbArgs::Fixed(1),
            // 3 args: `list_sublist(list, start, end)` (unchanged).
            // 2 args: `list_sublist(list, a_range)` - the range used as an
            // index selector, see `list_sublist_by_range`'s own doc comment.
            HardCodedFunction::ListSublist => ExpectedNbArgs::Variable(&[2, 3]),
            HardCodedFunction::ListSplitByValue => ExpectedNbArgs::Fixed(2),
            HardCodedFunction::Load => ExpectedNbArgs::Fixed(1),
            HardCodedFunction::LoadUtf8 => ExpectedNbArgs::Fixed(1),
            HardCodedFunction::MatrixCol => ExpectedNbArgs::Fixed(2),
            HardCodedFunction::MatrixGet => ExpectedNbArgs::Fixed(3),
            HardCodedFunction::MatrixHeight => ExpectedNbArgs::Fixed(1),
            HardCodedFunction::MatrixNew => ExpectedNbArgs::Variable(&[1, 3]),
            HardCodedFunction::MatrixRow => ExpectedNbArgs::Fixed(2),
            HardCodedFunction::MatrixSet => ExpectedNbArgs::Fixed(3),
            HardCodedFunction::MatrixSetCol => ExpectedNbArgs::Fixed(3),
            HardCodedFunction::MatrixSetRow => ExpectedNbArgs::Fixed(3),
            HardCodedFunction::MatrixWidth => ExpectedNbArgs::Fixed(1),
            HardCodedFunction::Max => ExpectedNbArgs::AtLeast(1),
            HardCodedFunction::Min => ExpectedNbArgs::AtLeast(1),
            HardCodedFunction::Mode0ByteToPenAt => ExpectedNbArgs::Fixed(2),
            HardCodedFunction::Mode1ByteToPenAt => ExpectedNbArgs::Fixed(2),
            HardCodedFunction::Mode2ByteToPenAt => ExpectedNbArgs::Fixed(2),
            HardCodedFunction::PenAtToMode0Byte => ExpectedNbArgs::Fixed(2),
            HardCodedFunction::PenAtToMode1Byte => ExpectedNbArgs::Fixed(2),
            HardCodedFunction::PenAtToMode2Byte => ExpectedNbArgs::Fixed(2),
            HardCodedFunction::PensToMode0Byte => ExpectedNbArgs::Fixed(2),
            HardCodedFunction::PensToMode1Byte => ExpectedNbArgs::Fixed(4),
            HardCodedFunction::PensToMode2Byte => ExpectedNbArgs::Fixed(8),
            HardCodedFunction::SectionLength => ExpectedNbArgs::Fixed(1),
            HardCodedFunction::SectionMmr => ExpectedNbArgs::Fixed(1),
            HardCodedFunction::CountNops => ExpectedNbArgs::Fixed(2),
            HardCodedFunction::CountNopsMax => ExpectedNbArgs::Fixed(2),
            HardCodedFunction::SizeOf => ExpectedNbArgs::Fixed(1),
            HardCodedFunction::SectionStart => ExpectedNbArgs::Fixed(1),
            HardCodedFunction::SectionStop => ExpectedNbArgs::Fixed(1),
            HardCodedFunction::SectionUsed => ExpectedNbArgs::Fixed(1),
            HardCodedFunction::StringConcat => ExpectedNbArgs::AtLeast(2),
            HardCodedFunction::StringFilter => ExpectedNbArgs::Fixed(2),
            HardCodedFunction::StringFormat => ExpectedNbArgs::AtLeast(1),
            HardCodedFunction::StringFromList => ExpectedNbArgs::Fixed(1),
            HardCodedFunction::StringGet => ExpectedNbArgs::Fixed(2),
            HardCodedFunction::StringLen => ExpectedNbArgs::Fixed(1),
            HardCodedFunction::StringMap => ExpectedNbArgs::Fixed(2),
            HardCodedFunction::StringNew => ExpectedNbArgs::Fixed(0),
            HardCodedFunction::StringPush => ExpectedNbArgs::Fixed(2),
            HardCodedFunction::StringUpperCase => ExpectedNbArgs::Fixed(1),
            HardCodedFunction::UnaryFunction(_) => ExpectedNbArgs::Fixed(1)
        }
    }

    pub fn by_name(name: &str) -> Option<&Function> {
        HARD_CODED_FUNCTIONS.get(name.to_lowercase().as_str())
    }

    pub fn name(&self) -> &str {
        HARD_CODED_FUNCTIONS
            .iter()
            .find_map(|(k, v)| {
                match v {
                    Function::HardCoded(v) => {
                        if v == self {
                            Some(k)
                        }
                        else {
                            None
                        }
                    },
                    _ => None
                }
            })
            .unwrap() // Cannot fail by definition
    }

    pub fn eval<E: AsRef<ExprResult> + Clone>(
        &self,
        env: &mut Env,
        params: &[E]
    ) -> Result<ExprResult, Box<AssemblerError>> {
        let expected_nb_args = self.expected_nb_args();
        let nb_args = params.len();

        expected_nb_args.validate(nb_args, self.name())?;

        match self {
            HardCodedFunction::Clamp => {
                Ok(maths::clamp(
                    params[0].as_ref(),
                    params[1].as_ref(),
                    params[2].as_ref()
                )?)
            },
            HardCodedFunction::BinaryFunction(bf) => {
                match bf {
                    BinaryFunction::Pow => Ok(maths::pow(params[0].as_ref(), params[1].as_ref())?),
                    BinaryFunction::Fmod => {
                        Ok(maths::fmod(params[0].as_ref(), params[1].as_ref())?)
                    },
                    BinaryFunction::Atan2 => {
                        Ok(maths::atan2(params[0].as_ref(), params[1].as_ref())?)
                    },
                    BinaryFunction::Hypot => {
                        Ok(maths::hypot(params[0].as_ref(), params[1].as_ref())?)
                    },
                    BinaryFunction::Ldexp => {
                        Ok(maths::ldexp(params[0].as_ref(), params[1].as_ref())?)
                    },
                    BinaryFunction::Fdim => {
                        Ok(maths::fdim(params[0].as_ref(), params[1].as_ref())?)
                    },
                    BinaryFunction::Fstep => {
                        Ok(maths::fstep(params[0].as_ref(), params[1].as_ref())?)
                    },
                    BinaryFunction::Fmax => {
                        Ok(maths::fmax(params[0].as_ref(), params[1].as_ref())?)
                    },
                    BinaryFunction::Fmin => {
                        Ok(maths::fmin(params[0].as_ref(), params[1].as_ref())?)
                    },
                    BinaryFunction::IsGreater => {
                        Ok(maths::isgreater(params[0].as_ref(), params[1].as_ref())?)
                    },
                    BinaryFunction::IsLess => {
                        Ok(maths::isless(params[0].as_ref(), params[1].as_ref())?)
                    },
                    BinaryFunction::Fremain => {
                        Ok(maths::fremain(params[0].as_ref(), params[1].as_ref())?)
                    },
                }
            },
            // ...existing code...
            HardCodedFunction::Mode0ByteToPenAt => {
                Ok(cpclib_image::pixels::mode0::byte_to_pens(
                    env.int_forward(params[0].as_ref())? as _
                )[env.int_forward(params[1].as_ref())? as usize % 2]
                    .number()
                    .into())
            },
            HardCodedFunction::Mode1ByteToPenAt => {
                Ok(cpclib_image::pixels::mode1::byte_to_pens(
                    env.int_forward(params[0].as_ref())? as _
                )[env.int_forward(params[1].as_ref())? as usize % 4]
                    .number()
                    .into())
            },
            HardCodedFunction::Mode2ByteToPenAt => {
                Ok(cpclib_image::pixels::mode2::byte_to_pens(
                    env.int_forward(params[0].as_ref())? as _
                )[env.int_forward(params[1].as_ref())? as usize % 8]
                    .number()
                    .into())
            },
            HardCodedFunction::PenAtToMode0Byte => {
                Ok(cpclib_image::pixels::mode0::pen_to_pixel_byte(
                    (env.int_forward(params[0].as_ref())? as u8 % 16).into(),
                    (env.int_forward(params[1].as_ref())? as u8 % 2).into()
                )
                .into())
            },
            HardCodedFunction::PenAtToMode1Byte => {
                Ok(cpclib_image::pixels::mode1::pen_to_pixel_byte(
                    (env.int_forward(params[0].as_ref())? as u8 % 4).into(),
                    env.int_forward(params[1].as_ref())? as u8 % 4
                )
                .into())
            },
            HardCodedFunction::PenAtToMode2Byte => {
                Ok(cpclib_image::pixels::mode2::pen_to_pixel_byte(
                    (env.int_forward(params[0].as_ref())? as u8 % 2).into(),
                    (env.int_forward(params[1].as_ref())? as u8 % 8).into()
                )
                .into())
            },
            HardCodedFunction::PensToMode0Byte => {
                Ok(cpclib_image::pixels::mode0::pens_to_byte(
                    env.int_forward(params[0].as_ref())?.into(),
                    env.int_forward(params[1].as_ref())?.into()
                )
                .into())
            },
            HardCodedFunction::PensToMode1Byte => {
                Ok(cpclib_image::pixels::mode1::pens_to_byte(
                    env.int_forward(params[0].as_ref())?.into(),
                    env.int_forward(params[1].as_ref())?.into(),
                    env.int_forward(params[2].as_ref())?.into(),
                    env.int_forward(params[3].as_ref())?.into()
                )
                .into())
            },
            HardCodedFunction::PensToMode2Byte => {
                Ok(cpclib_image::pixels::mode2::pens_to_byte(
                    env.int_forward(params[0].as_ref())?.into(),
                    env.int_forward(params[1].as_ref())?.into(),
                    env.int_forward(params[2].as_ref())?.into(),
                    env.int_forward(params[3].as_ref())?.into(),
                    env.int_forward(params[4].as_ref())?.into(),
                    env.int_forward(params[5].as_ref())?.into(),
                    env.int_forward(params[6].as_ref())?.into(),
                    env.int_forward(params[7].as_ref())?.into()
                )
                .into())
            },
            HardCodedFunction::ListNew => {
                Ok(list_new(
                    params[0].as_ref().int_value()? as _,
                    params[1].as_ref().clone()
                ))
            },
            HardCodedFunction::ListSet => {
                let (result, warnings) = list_set(
                    params[0].as_ref().materialize(),
                    params[1].as_ref().int_value()? as _,
                    params[2].as_ref().clone()
                )?;
                env.add_expression_warnings(warnings);
                Ok(result)
            },
            HardCodedFunction::ListGet => {
                list_get(params[0].as_ref(), params[1].as_ref().int_value()? as _)
            },
            HardCodedFunction::RangeStepBy => {
                range_step_by(params[0].as_ref(), params[1].as_ref().int_value()?)
            },
            HardCodedFunction::ListPush => {
                list_push(params[0].as_ref().materialize(), params[1].as_ref().clone())
            },
            HardCodedFunction::ListExtend => {
                list_extend(params[0].as_ref().materialize(), params[1].as_ref().clone())
            },
            HardCodedFunction::ListLen => list_len(params[0].as_ref()),
            HardCodedFunction::ListReverse => list_reverse(params[0].as_ref().materialize()),
            HardCodedFunction::ListFilter => {
                list_filter(env, &params[0].as_ref().materialize(), params[1].as_ref())
            },
            HardCodedFunction::ListMap => {
                list_map(env, &params[0].as_ref().materialize(), params[1].as_ref())
            },
            HardCodedFunction::ListFold => {
                list_fold(
                    env,
                    &params[0].as_ref().materialize(),
                    params[1].as_ref(),
                    params[2].as_ref()
                )
            },
            HardCodedFunction::ListPositionPredicate => {
                list_position_predicate(env, &params[0].as_ref().materialize(), params[1].as_ref())
            },
            HardCodedFunction::ListPositionValue => {
                list_position_value(env, &params[0].as_ref().materialize(), params[1].as_ref())
            },

            HardCodedFunction::ListSublist => {
                if params.len() == 2 {
                    list_sublist_by_range(params[0].as_ref(), params[1].as_ref())
                }
                else {
                    list_sublist(
                        params[0].as_ref(),
                        params[1].as_ref().int_value()? as _,
                        params[2].as_ref().int_value()? as _
                    )
                }
            },
            HardCodedFunction::ListSplitByValue => {
                list_split_by_value(&params[0].as_ref().materialize(), params[1].as_ref())
            },
            HardCodedFunction::StringPush => {
                string_push(params[0].as_ref().clone(), params[1].as_ref().clone())
            },
            HardCodedFunction::StringFromList => string_from_list(params[0].as_ref().clone()),
            HardCodedFunction::StringFormat => {
                let (result, warnings) = string_format(params)?;
                env.add_expression_warnings(warnings);
                Ok(result)
            },
            HardCodedFunction::Assemble => assemble(params[0].as_ref().clone(), env),
            HardCodedFunction::StringConcat => {
                let mut base = params[0].as_ref().clone();
                for param in &params[1..] {
                    base = string_push(base, param.as_ref().clone())?
                }
                Ok(base)
            },
            HardCodedFunction::ListSort => list_sort(params[0].as_ref().materialize()),
            HardCodedFunction::ListArgsort => list_argsort(&params[0].as_ref().materialize()),

            HardCodedFunction::StringNew => {
                string_new(
                    params[0].as_ref().int_value()? as _,
                    params[1].as_ref().clone()
                )
            },
            HardCodedFunction::StringFilter => {
                string_filter(env, params[0].as_ref(), params[1].as_ref())
            },
            HardCodedFunction::StringMap => string_map(env, params[0].as_ref(), params[1].as_ref()),
            HardCodedFunction::StringLen => string_len(params[0].as_ref()),
            HardCodedFunction::StringGet => {
                string_get(params[0].as_ref(), params[1].as_ref().int_value()? as _)
            },
            HardCodedFunction::StringUpperCase => string_upper_case(params[0].as_ref()),
            HardCodedFunction::MatrixNew => {
                if nb_args == 3 {
                    Ok(matrix_new(
                        params[0].as_ref().int_value()? as _,
                        params[1].as_ref().int_value()? as _,
                        params[2].as_ref().clone()
                    ))
                }
                else {
                    debug_assert!(nb_args == 1);
                    matrix_from_list(params[0].as_ref())
                }
            },
            HardCodedFunction::MatrixSet => {
                matrix_set(
                    params[0].as_ref().clone(),
                    params[1].as_ref().int_value()? as _,
                    params[2].as_ref().int_value()? as _,
                    params[3].as_ref().clone()
                )
            },
            HardCodedFunction::MatrixGet => {
                matrix_get(
                    params[0].as_ref(),
                    params[1].as_ref().int_value()? as _,
                    params[2].as_ref().int_value()? as _
                )
            },
            HardCodedFunction::MatrixCol => {
                matrix_col(params[0].as_ref(), params[1].as_ref().int_value()? as _)
            },
            HardCodedFunction::MatrixRow => {
                matrix_row(params[0].as_ref(), params[1].as_ref().int_value()? as _)
            },
            HardCodedFunction::MatrixSetRow => {
                matrix_set_row(
                    params[0].as_ref().clone(),
                    params[1].as_ref().int_value()? as _,
                    params[2].as_ref()
                )
            },
            HardCodedFunction::MatrixSetCol => {
                matrix_set_col(
                    params[0].as_ref().clone(),
                    params[1].as_ref().int_value()? as _,
                    params[2].as_ref()
                )
            },
            HardCodedFunction::MatrixWidth => matrix_width(params[0].as_ref()),
            HardCodedFunction::MatrixHeight => matrix_height(params[0].as_ref()),
            HardCodedFunction::Load => {
                let fname = params[0].as_ref().string()?;
                // `env` is `&mut Env` here; `Fname` only has a `From` impl for
                // `(&str, &Env)`, so this `.as_ref()` is the mut->shared
                // downgrade the `Into<Fname>` bound actually needs - not a
                // no-op, despite clippy's heuristic (it misses that case).
                #[allow(clippy::useless_asref)]
                let (data, _) =
                    file::load_file((fname, env.as_ref()), env.options().parse_options())?;
                let data = Vec::from(data);
                Ok(ExprResult::from(data.as_slice()))
            },
            HardCodedFunction::LoadUtf8 => {
                let fname = params[0].as_ref().string()?;
                // `env` is `&mut Env` here; `Fname` only has a `From` impl for
                // `(&str, &Env)`, so this `.as_ref()` is the mut->shared
                // downgrade the `Into<Fname>` bound actually needs - not a
                // no-op, despite clippy's heuristic (it misses that case).
                #[allow(clippy::useless_asref)]
                let (data, _) =
                    file::load_file((fname, env.as_ref()), env.options().parse_options())?;
                let data = String::from_utf8(data.into()).map_err(|e| {
                    Box::new(AssemblerError::AssemblingError {
                        msg: format!("File {fname} is not valid UTF-8: {e}")
                    })
                })?;
                Ok(ExprResult::from(data))
            },
            // a structure name evaluates to its size in bytes: this is only a more explicit way to write it
            HardCodedFunction::SizeOf => Ok(ExprResult::from(params[0].as_ref().int_value()?)),
            HardCodedFunction::CountNops => countnops(params[0].as_ref(), params[1].as_ref(), env),
            HardCodedFunction::CountNopsMax => {
                countnops_max(params[0].as_ref(), params[1].as_ref(), env)
            },
            HardCodedFunction::SectionStart => section_start(params[0].as_ref().string()?, env),
            HardCodedFunction::SectionStop => section_stop(params[0].as_ref().string()?, env),
            HardCodedFunction::SectionLength => section_length(params[0].as_ref().string()?, env),
            HardCodedFunction::SectionUsed => section_used(params[0].as_ref().string()?, env),
            HardCodedFunction::SectionMmr => section_mmr(params[0].as_ref().string()?, env),
            HardCodedFunction::BinaryTransform => {
                let crunch_type = params[1].as_ref().string()?;
                let crunch_type = match crunch_type.to_uppercase().as_bytes() {
                    #[cfg(not(target_arch = "wasm32"))]
                    b"LZEXO" => CrunchType::LZEXO,
                    #[cfg(not(target_arch = "wasm32"))]
                    b"LZ4" => CrunchType::LZ4,
                    b"LZ48" => CrunchType::LZ48,
                    b"LZ49" => CrunchType::LZ49,
                    #[cfg(not(target_arch = "wasm32"))]
                    b"LZSHRINKLER" => CrunchType::Shrinkler,
                    b"LZX7" => CrunchType::LZX7,
                    #[cfg(not(target_arch = "wasm32"))]
                    b"LZX0" => CrunchType::Zx0,
                    #[cfg(not(target_arch = "wasm32"))]
                    b"LZAPU" => CrunchType::LZAPU,
                    #[cfg(not(target_arch = "wasm32"))]
                    b"LZPUCRUNCH" => CrunchType::Pucrunch,
                    #[cfg(not(target_arch = "wasm32"))]
                    b"LZLZM" => CrunchType::BzLzm,
                    #[cfg(not(target_arch = "wasm32"))]
                    b"LZLZM_BACKWARD" => CrunchType::BackwardBzLzm,
                    #[cfg(not(target_arch = "wasm32"))]
                    b"LZEF8" => CrunchType::BzEf8,
                    #[cfg(not(target_arch = "wasm32"))]
                    b"LZEF8_BACKWARD" => CrunchType::BackwardBzEf8,
                    #[cfg(not(target_arch = "wasm32"))]
                    b"LZBX0" => CrunchType::BzBx0,
                    #[cfg(not(target_arch = "wasm32"))]
                    b"LZBX0_BACKWARD" => CrunchType::BackwardBzBx0,
                    #[cfg(not(target_arch = "wasm32"))]
                    b"LZBX2" => CrunchType::BzBx2,
                    #[cfg(not(target_arch = "wasm32"))]
                    b"LZBX2_BACKWARD" => CrunchType::BackwardBzBx2,
                    _ => {
                        return Err(Box::new(AssemblerError::AssemblingError {
                            msg: format!("{crunch_type} is not a valid crunch")
                        }));
                    }
                };

                let (oks, errs): (Vec<u8>, Vec<ExpressionTypeError>) = params[0]
                    .as_ref()
                    .list_content()
                    .iter()
                    .map(|item| env.int_forward(item).map(|v| v as u8))
                    .partition_map(|res| {
                        match res {
                            Ok(val) => either::Either::Left(val),
                            Err(e) => either::Either::Right(e)
                        }
                    });
                if !errs.is_empty() {
                    return Err(Box::new(AssemblerError::MultipleErrors {
                        errors: errs
                            .into_iter()
                            .map(|e| Box::new(AssemblerError::ExpressionTypeError(e)))
                            .collect()
                    }));
                }
                let data = oks;

                let data = crunch_type.compress(&data)?;
                let data = ExprResult::from(data.as_slice());
                // TODO find a way to handle the side effects of the compression (extra variables to set up)
                eprintln!(
                    "Warning: Hard coded function 'binary_transform' does not handle side effects of the compression"
                );
                Ok(data)
            },
            HardCodedFunction::UnaryFunction(unary_function) => {
                match unary_function {
                    UnaryFunction::High => Ok(maths::high(params[0].as_ref())?),
                    UnaryFunction::Low => Ok(maths::low(params[0].as_ref())?),
                    UnaryFunction::Char => Ok(maths::char(params[0].as_ref())?),
                    UnaryFunction::Floor => Ok(maths::floor(params[0].as_ref())?),
                    UnaryFunction::Ceil => Ok(maths::ceil(params[0].as_ref())?),
                    UnaryFunction::Frac => Ok(maths::frac(params[0].as_ref())?),
                    UnaryFunction::Int => Ok(maths::int(params[0].as_ref())?),
                    UnaryFunction::Sin => Ok(maths::sin(params[0].as_ref(), env)?),
                    UnaryFunction::Cos => Ok(maths::cos(params[0].as_ref())?),
                    UnaryFunction::ASin => Ok(maths::asin(params[0].as_ref())?),
                    UnaryFunction::ACos => Ok(maths::acos(params[0].as_ref())?),
                    UnaryFunction::Abs => Ok(maths::abs(params[0].as_ref())?),
                    UnaryFunction::Ln => Ok(maths::ln(params[0].as_ref())?),
                    UnaryFunction::Log10 => Ok(maths::log10(params[0].as_ref())?),
                    UnaryFunction::Exp => Ok(maths::exp(params[0].as_ref())?),
                    UnaryFunction::Sqrt => Ok(maths::sqrt(params[0].as_ref())?),
                    UnaryFunction::Peek => Ok(maths::peek(params[0].as_ref(), env)?)
                }
            },
            HardCodedFunction::Min => Ok(maths::min(params)?),
            HardCodedFunction::Max => Ok(maths::max(params)?)
        }
    }
}

impl Function {
    /// # Safety
    /// Be sure the function lives shorter than inner
    pub unsafe fn new_located<S1: AsRef<str>, S2: Borrow<str>>(
        name: &S1,
        args: &[S2],
        inner: Vec<ProcessedToken<'_, LocatedToken>>
    ) -> Result<Self, Box<AssemblerError>> {
        unsafe {
            if inner.is_empty() {
                return Err(Box::new(AssemblerError::FunctionWithEmptyBody(
                    name.as_ref().to_owned()
                )));
            }

            let inner = std::mem::transmute::<
                Vec<ProcessedToken<'_, LocatedToken>>,
                Vec<ProcessedToken<'static, LocatedToken>>
            >(inner);

            Ok(Function::Located(AnyFunction::new(name, args, inner)))
        }
    }

    /// # Safety
    /// Be sure the function lives shorter than inner
    pub unsafe fn new_standard<S1: AsRef<str>, S2: Borrow<str>>(
        name: &S1,
        args: &[S2],
        inner: Vec<ProcessedToken<'_, Token>>
    ) -> Result<Self, Box<AssemblerError>> {
        unsafe {
            if inner.is_empty() {
                return Err(Box::new(AssemblerError::FunctionWithEmptyBody(
                    name.as_ref().to_owned()
                )));
            }

            let inner = std::mem::transmute::<
                Vec<ProcessedToken<'_, Token>>,
                Vec<ProcessedToken<'static, Token>>
            >(inner);

            Ok(Function::Standard(AnyFunction::new(name, args, inner)))
        }
    }

    pub fn eval<E: AsRef<ExprResult> + Clone>(
        &self,
        env: &mut Env,
        params: &[E]
    ) -> Result<ExprResult, Box<AssemblerError>> {
        match self {
            Self::Located(f) => f.eval(env, params),
            Self::Standard(f) => f.eval(env, params),
            Self::HardCoded(f) => f.eval(env, params)
        }
    }
}

pub trait FunctionBuilder {
    /// # Safety
    /// Same lifetime contract as `Function::new_located`/`Function::new_standard`.
    unsafe fn build<S1: AsRef<str>, S2: Borrow<str>>(
        name: &S1,
        args: &[S2],
        inner: Vec<Self>
    ) -> Result<Function, Box<AssemblerError>>
    where
        Self: Sized;
}

impl FunctionBuilder for ProcessedToken<'_, LocatedToken> {
    unsafe fn build<S1: AsRef<str>, S2: Borrow<str>>(
        name: &S1,
        args: &[S2],
        inner: Vec<Self>
    ) -> Result<Function, Box<AssemblerError>>
    where
        Self: Sized
    {
        unsafe { Function::new_located(name, args, inner) }
    }
}

impl FunctionBuilder for ProcessedToken<'_, Token> {
    unsafe fn build<S1: AsRef<str>, S2: Borrow<str>>(
        name: &S1,
        args: &[S2],
        inner: Vec<Self>
    ) -> Result<Function, Box<AssemblerError>>
    where
        Self: Sized
    {
        unsafe { Function::new_standard(name, args, inner) }
    }
}

/// Assemble a simple listing with no directives.
/// Warning !!! As the env is read only, we cannot assemble directly inside
/// To overcome that, we use a bank in a copied Env. It has not been deeply tested
pub fn assemble(code: ExprResult, base_env: &Env) -> Result<ExprResult, Box<AssemblerError>> {
    // Not a real build phase - an internal, disposable sub-assembly (e.g.
    // for an `ASM(...)`-style function call) must not leak into a caller's
    // progress stream. See `cpclib_asm::progress::suppress_progress_sink`'s
    // own doc.
    let _suppressed = crate::progress::suppress_progress_sink();

    let code = match code {
        ExprResult::String(code) => code,
        _ => {
            return Err(Box::new(AssemblerError::ExpressionError(
                ExpressionError::OwnError(Box::new(AssemblerError::AssemblingError {
                    msg: "Wrong type. String expected".to_owned()
                }))
            )));
        }
    };

    let builder = base_env
        .options()
        .clone()
        .context_builder()
        .set_state(ParsingState::GeneratedLimited)
        .set_context_name("Generated source");

    let tokens = crate::parse_z80_with_context_builder(code, builder)?;

    let mut env = Env::new(base_env.options().clone());
    env.symbols = base_env.symbols().clone();
    let _ = env.start_new_pass();
    env.visit_page_or_bank::<Expr>(None)?; // assemble in a new bank
    env.visit_listing(&tokens)?;
    let bank_info = env.free_banks.pages.pop().unwrap();
    match &bank_info.1.startadr {
        Some(startadr) => {
            let bytes = bank_info.0[*startadr as _..=bank_info.1.maxadr as _]
                .iter()
                .map(|b| ExprResult::from(*b))
                .collect_vec();
            Ok(ExprResult::List(bytes.into()))
        },
        None => Ok(ExprResult::List(Default::default()))
    }
}
