//! The parser: recursive descent for statements, precedence climbing for
//! binary operators (ADR 0026 section 3). It drives the [`Lexer`] one
//! token at a time, builds the [`Ast`] and records declarations and
//! identifier occurrences in the [`ScopeTree`]. All early errors of the
//! supported subset are reported here, at the first error in the source
//! (§16.1.5).
//!
//! Goal symbols: the parser asks the lexer for tokens with the `Div` goal
//! and re-scans a token where the syntactic context needs another goal:
//! `/` and `/=` where a primary expression starts become a regular
//! expression literal, and the `}` that ends a template substitution
//! continues the template (§12, memo 2.2).
//!
//! Recursion: every recursive level charges the shared recursion budget
//! (ADR 0026 section 9), and each link of a left-associative chain
//! (`a + b + c`, `a.b.c`, `f()()`) charges it too, because it makes the
//! tree one level deeper. Exceeding the budget is a `RangeError`, as in
//! Chromium.
//!
//! Cover grammars (§5.1.4, memo 2.2): an array or object literal before
//! `=` becomes an assignment pattern, and the expression before `=>`
//! becomes the parameters of an arrow function, by converting the tree
//! ([`patterns`]). The identifier occurrences, scopes and functions of
//! arrow parameters are recorded in the enclosing scope first; the
//! conversion moves them into the arrow's scope ([`Recorded`]). Each item
//! moves at most once, so the conversion is linear. The early errors
//! that only an expression has (`CoverInitializedName`, duplicate
//! `__proto__`) wait until the expression is known not to be a pattern
//! ([`Parser::cover_error`]).
//!
//! `await` and `yield` depend on the context ([`AwaitMode`],
//! [`Context::generator`]); class bodies are strict mode code and check
//! their private names when the outermost class ends ([`classes`]).
//!
//! The entries: scripts ([`parse_script`]), modules ([`parse_module`],
//! with [`modules`]) and eval code ([`parse_eval`], whose early errors
//! depend on the call site, [`EvalContext`]). The parser covers the whole
//! ES2025 grammar; the lexer checks regular expression literals with
//! `swb-js-regexp`.

#[cfg(test)]
mod class_name_tests;
#[cfg(test)]
mod class_tests;
mod classes;
#[cfg(test)]
mod dynamic_tests;
#[cfg(test)]
mod eval_tests;
mod expressions;
mod functions;
mod lazy;
#[cfg(test)]
mod module_tests;
mod modules;
#[cfg(test)]
mod pattern_tests;
mod patterns;
mod statements;
#[cfg(test)]
mod tests;

use swb_hash::{HashMap, HashSet};
use swb_js_text::{CodeUnit, RecursionBudget, Str16};

use crate::ast::{
    Ast, Declarator, ExprId, FunctionId, FunctionKind, Ident, List, PatternId, PatternProperty,
    Property, RefId, ScopeId, StmtId, SwitchCase, TemplateElement,
};
use crate::error::ParseError;
use crate::interner::{Interner, NameId, names};
use crate::lexer::{Lexer, LexerOptions, MAX_SOURCE_LEN};
use crate::messages;
use crate::module::ModuleRecord;
use crate::scope::{CodeKind, Redeclared, ScopeKind, ScopeTree, analysis};
use crate::token::{Goal, Legacy, Token, TokenKind, TokenValue};

/// The budget weight of one recursive parser level (a statement or an
/// assignment expression). Measured stack use per nesting level, in a
/// debug build (`opt-level = 1`) and a release build: up to 2,080 bytes
/// (nested template substitutions), 1,856 (parentheses, arrays, objects),
/// 1,792 (call arguments); statements 470 to 1,150. The weight leaves a
/// margin of about 1.5.
pub(crate) const LEVEL_WEIGHT: u32 = 3072;

/// The budget weight of a unary operator, `new` or the right operand of
/// `**` (measured: up to 480 bytes per level).
pub(crate) const SMALL_WEIGHT: u32 = 768;

/// The extra budget weight of a function: a nested function expression
/// costs up to 5,330 bytes per level, of which two levels are charged
/// with [`LEVEL_WEIGHT`].
pub(crate) const FUNCTION_WEIGHT: u32 = 2048;

/// The budget weight of one link of a left-associative chain: one more
/// tree level, which later passes that recurse over the tree pay for.
/// A pass that recurses over the tree must use at most this much stack
/// per level (in a debug build), or charge the budget itself.
pub(crate) const CHAIN_WEIGHT: u32 = 256;

/// The result type of the parser.
pub(crate) type PResult<T> = Result<T, ParseError>;

/// Runs `$body` with a [`Parser`] for `$source` (either width) bound to
/// `$parser`, after the length check; gives the budget back.
macro_rules! run_parser {
    ($source:expr, $budget:ident, $code:expr, |$parser:ident| $body:expr) => {{
        let source = $source;
        check_source_len(source.len())?;
        let initial = *$budget;
        let result = match source {
            Str16::Latin1(units) => {
                let $parser = Parser::new(units, $budget, $code);
                $body
            }
            Str16::Wide(units) => {
                let $parser = Parser::new(units, $budget, $code);
                $body
            }
        };
        *$budget = initial;
        result
    }};
}

pub use lazy::{FunctionForm, LazyFunction, LazyScript, OuterBinding, parse_lazy_function};

/// A parsed and analysed script.
#[derive(Debug)]
pub struct Script {
    /// The nodes.
    pub ast: Ast,
    /// The scopes, bindings and identifier occurrences, with the results
    /// of the scope analysis.
    pub scopes: ScopeTree,
    /// The names of the script.
    pub names: Interner,
    /// The top-level code: a [`FunctionKind::Script`] function (also for
    /// indirect eval code), a [`FunctionKind::Eval`] function (direct
    /// eval code) or a [`FunctionKind::Module`] function.
    pub top: FunctionId,
    /// For a module: its module records (§16.2.1.7.1 `ParseModule`).
    pub module: Option<ModuleRecord>,
    /// For the source of a `Function` constructor call
    /// ([`parse_dynamic_function`]): the function that it creates.
    pub dynamic_function: Option<FunctionId>,
}

impl Script {
    /// The text of a name (lossy for lone surrogates).
    pub fn name_text(&self, name: NameId) -> String {
        self.names
            .get(name)
            .map(Str16::to_string_lossy)
            .unwrap_or_default()
    }

    /// Drops what only the parse and the analysis need, and the spare room of the tables: for a
    /// script that is kept. Returns the bytes that are left.
    pub fn trim(&mut self) -> usize {
        self.ast.trim();
        self.scopes.trim();
        self.names.trim();
        self.ast.heap_size() + self.scopes.heap_size() + self.names.names_size()
    }
}

/// Checks the length of a source: offsets are `u32`, so a source has
/// fewer than 2^31 code units (ADR 0026 section 3).
pub fn check_source_len(len: usize) -> Result<(), ParseError> {
    if len > MAX_SOURCE_LEN {
        return Err(ParseError::syntax(0, messages::SOURCE_TOO_LONG));
    }
    Ok(())
}

/// Parses a classic script (ECMA-262 §16.1.5 `ParseScript`) and runs the
/// scope analysis. `budget` is the shared recursion budget: the parse
/// charges it while it nests and gives everything back when it returns.
pub fn parse_script(source: Str16<'_>, budget: &mut RecursionBudget) -> Result<Script, ParseError> {
    run_parser!(source, budget, CodeKind::Script, |parser| parser
        .parse_script())
}

/// Parses a module (§16.2.1.7.1 `ParseModule`): the Module goal (strict
/// mode code, `await` at the top level, imports and exports, no
/// HTML-like comments), the module early errors (§16.2.1.1) and the
/// module records ([`Script::module`]). The top-level declarations are
/// bindings of the module environment; see [`crate::ModuleRecord`] for
/// the contract with the linker.
pub fn parse_module(source: Str16<'_>, budget: &mut RecursionBudget) -> Result<Script, ParseError> {
    run_parser!(source, budget, CodeKind::Module, |parser| parser
        .parse_module())
}

/// Parses eval code (§19.2.1.1 `PerformEval`): a script whose early
/// errors depend on the call site ([`EvalContext`]). The top-level code is
/// a [`FunctionKind::Eval`] function for direct eval (its unresolved
/// names resolve against the caller, [`crate::Resolution::Caller`]) and a
/// [`FunctionKind::Script`] function for indirect eval; its top scope is a
/// [`crate::ScopeKind::Eval`].
pub fn parse_eval(
    source: Str16<'_>,
    context: &EvalContext,
    budget: &mut RecursionBudget,
) -> Result<Script, ParseError> {
    let code = if context.direct {
        CodeKind::DirectEval
    } else {
        CodeKind::IndirectEval
    };
    run_parser!(source, budget, code, |parser| parser.parse_eval(context))
}

/// Parses the source text that `CreateDynamicFunction` (§20.2.1.1.1)
/// assembles for a normal function: `(function anonymous(` P `\n) {\n`
/// body `\n})`, where `params_end` is the offset of the `)` after P.
/// The parentheses make the function an expression; positions on the first
/// line count them, as in V8. [`Script::dynamic_function`] is the
/// function; it has no binding of its name `anonymous`.
///
/// The specification parses the parameters and the body separately, so
/// that neither can end the other's part early (`Function('/*', '*/){')`).
/// The parse checks the same with positions: the parameter list must end
/// at `params_end` (else V8's "Arg string terminates parameters early" or
/// "Unexpected end of arg string"), and the script must be exactly the
/// parenthesized function, whose body then ends at the final `}` (else
/// "Single function literal required"). Neither part can contain a token
/// that crosses into the other: the parts are separated by line
/// terminators, which no string literal, regular expression or `//`
/// comment crosses, and a template or `/*` comment that crossed would put
/// the end of the parameters or of the function elsewhere.
pub fn parse_dynamic_function(
    source: Str16<'_>,
    params_end: u32,
    budget: &mut RecursionBudget,
) -> Result<Script, ParseError> {
    run_parser!(source, budget, CodeKind::IndirectEval, |parser| parser
        .parse_dynamic_function(params_end))
}

/// Parses the source text of an event handler (HTML "getting the current
/// value of the event handler",
/// <https://html.spec.whatwg.org/multipage/webappapis.html#getting-the-current-value-of-the-event-handler>):
/// `(function NAME(PARAMS) {\n` body `\n})`, with the checks of
/// [`parse_dynamic_function`] (the parameters end at `params_end`, the
/// script is exactly the parenthesized function) and its function without
/// a binding of its name. The difference: the code is direct eval code,
/// so the names that the function does not declare resolve against an
/// outer environment ([`crate::Resolution::Caller`]); the engine looks
/// them up in the object environments of the handler's scope (the
/// element, its form owner, the document) and then in the global
/// environment.
pub fn parse_event_handler(
    source: Str16<'_>,
    params_end: u32,
    budget: &mut RecursionBudget,
) -> Result<Script, ParseError> {
    let result = run_parser!(source, budget, CodeKind::DirectEval, |parser| parser
        .parse_dynamic_function(params_end));
    // Chromium parses the body of a handler alone, so a body that ends
    // the function early fails at its first `}` ("Unexpected token '}'")
    // and not as a source text that is not a single function.
    result.map_err(|error| {
        if error.message != messages::SINGLE_FUNCTION_LITERAL {
            return error;
        }
        let brace = source
            .units()
            .enumerate()
            .skip(params_end as usize)
            .find(|&(_, unit)| unit == u16::from(b'}'))
            .map_or(0, |(index, _)| index as u32);
        ParseError::syntax(brace, "Unexpected token '}'")
    })
}

/// The state of the parse of a `Function` constructor source
/// ([`parse_dynamic_function`]).
#[derive(Clone, Copy, Debug)]
pub(crate) struct DynamicFunction {
    /// The offset of the `)` that must end the parameter list.
    params_end: u32,
    /// The function, once its `function` keyword was parsed (the first
    /// function of the source, at offset 1).
    function: Option<FunctionId>,
}

/// [`parse_script`] with explicit analysis limits, for tests.
#[cfg(test)]
pub(crate) fn parse_script_with_limits(
    source: &[u16],
    limits: analysis::Limits,
) -> Result<Script, ParseError> {
    let mut budget = RecursionBudget::default();
    let mut parser = Parser::new(source, &mut budget, CodeKind::Script);
    parser.limits = limits;
    parser.parse_script()
}

/// The context of a direct eval call (§19.2.1.1 `PerformEval`), which
/// decides early errors of the eval code. The default is an indirect
/// eval (global code).
#[derive(Clone, Debug, Default)]
pub struct EvalContext {
    /// A direct eval: the code runs in the caller's environment.
    pub direct: bool,
    /// The caller is strict mode code (`strictCaller`); only for direct
    /// eval.
    pub strict: bool,
    /// The call is in a function (`inFunction`: `new.target` is allowed).
    pub in_function: bool,
    /// The function has a home object (`inMethod`: `super` properties).
    pub in_method: bool,
    /// The function is a derived constructor (`inDerivedConstructor`:
    /// `super(...)`).
    pub in_derived_constructor: bool,
    /// The function is a class field initializer or static block
    /// (`inClassFieldInitializer`: `arguments` is an early error).
    pub in_class_field_initializer: bool,
    /// The private names of the classes around the call, with their `#`
    /// (the descriptions of the caller's `PrivateEnvironment` chain). A
    /// caller in a class is class code, which is strict.
    pub private_names: Vec<swb_js_text::String16>,
}

/// What kind of statement position a statement is in (for function and
/// lexical declarations, which only a statement list allows).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StmtContext {
    /// An element of a statement list (block, function body, script).
    ListItem,
    /// The body of an `if` or `else`: a sloppy-mode function declaration
    /// is allowed (Annex B.3.3).
    If,
    /// The body of a labelled statement in a statement list: a sloppy-mode
    /// function declaration is allowed (Annex B.3.1).
    LabelInList,
    /// Any other single statement (loop bodies, labels there).
    Other,
}

/// A label in scope.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Label {
    name: NameId,
    /// Whether it labels an iteration statement (`continue` may name it).
    is_loop: bool,
    /// Whether it labels a block.
    is_block: bool,
}

/// What `await` is in the current context (the `[Await]` parameter of
/// the grammar, §15.8).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AwaitMode {
    /// `[~Await]`: an identifier (in scripts outside async functions).
    Identifier,
    /// `[+Await]` in an async function: `await` starts an
    /// `AwaitExpression` (an early error in the parameters).
    Expression,
    /// `[+Await]` where no `AwaitExpression` may run: a class static
    /// block (§15.7.1 "Contains await") and, as in V8, a static field
    /// initializer. `await` is a reserved word there.
    Reserved,
}

/// The state of the function being parsed.
#[derive(Clone, Debug)]
pub(crate) struct Context {
    function: FunctionId,
    kind: FunctionKind,
    strict: bool,
    generator: bool,
    /// What `await` is here.
    await_mode: AwaitMode,
    /// Labels at indices below this belong to enclosing functions.
    label_base: usize,
    /// The number of enclosing iteration statements in this function.
    iterations: u32,
    /// The number of enclosing `switch` statements in this function
    /// (an unlabelled `break` may leave them).
    switches: u32,
    /// The name of the function, for the retroactive strict mode check.
    name: Option<(NameId, u32)>,
    /// The parameters, for the retroactive strict mode check.
    params: List<PatternId>,
    /// The offset of the first repeated parameter name.
    duplicate_param: Option<u32>,
    /// Whether the parameter list is simple (identifiers only,
    /// §15.1.3): a "use strict" directive needs it.
    simple_params: bool,
    /// Whether the parser is in the parameter list of this function (a
    /// generator's parameters cannot contain `yield`).
    in_params: bool,
    /// The offset of the last `yield` expression of the function (an
    /// arrow function's parameters cannot contain one, §15.3.1).
    last_yield: Option<u32>,
    /// The number of direct `eval` calls of the function (not in nested
    /// functions).
    direct_evals: u32,
    /// The direct `eval` calls in sloppy mode code of the function, and
    /// those of them in its parameter list.
    sloppy_evals: u32,
    sloppy_param_evals: u32,
    /// The offset of the last `await` expression of the function (an
    /// arrow function's parameters cannot contain one, §15.3.1, §15.9.1).
    last_await: Option<u32>,
    /// The offset of the last `await` used as an identifier in the code
    /// of the function (also in the parameters of arrow functions in it):
    /// an error in the head of an async arrow function (§15.9).
    last_await_name: Option<u32>,
    /// Whether `new.target` is allowed: in non-arrow functions, and in
    /// arrow functions inside them (§15.1.1, §16.1.1).
    new_target: bool,
    /// Whether `super.x` and `super[x]` are allowed: in methods,
    /// accessors, constructors and class initializers, and in arrow
    /// functions inside them (§15.4.1, §15.2.1).
    super_property: bool,
    /// Whether `super(...)` is allowed: in derived constructors and in
    /// arrow functions inside them (§15.7.1).
    super_call: bool,
    /// Whether an `arguments` reference is an early error: in class field
    /// initializers and static blocks, and in arrow functions inside them
    /// (`ContainsArguments`, §15.7.1).
    arguments_forbidden: bool,
}

impl Context {
    fn new(
        function: FunctionId,
        kind: FunctionKind,
        strict: bool,
        generator: bool,
        label_base: usize,
    ) -> Self {
        Context {
            function,
            kind,
            strict,
            generator,
            label_base,
            iterations: 0,
            switches: 0,
            name: None,
            params: List::EMPTY,
            duplicate_param: None,
            simple_params: true,
            in_params: false,
            last_yield: None,
            direct_evals: 0,
            sloppy_evals: 0,
            sloppy_param_evals: 0,
            await_mode: AwaitMode::Identifier,
            last_await: None,
            last_await_name: None,
            new_target: !matches!(
                kind,
                FunctionKind::Script
                    | FunctionKind::Arrow
                    | FunctionKind::Eval
                    | FunctionKind::Module
            ),
            super_property: kind.has_home_object(),
            super_call: kind == FunctionKind::DerivedConstructor,
            arguments_forbidden: matches!(
                kind,
                FunctionKind::InstanceInitializer | FunctionKind::StaticInitializer
            ),
        }
    }

    /// The context of an arrow function in this one: `this`,
    /// `new.target`, `super` and `arguments` are the enclosing function's.
    fn arrow(&self, function: FunctionId, label_base: usize, is_async: bool) -> Context {
        let mut arrow = Context::new(
            function,
            FunctionKind::Arrow,
            self.strict,
            false,
            label_base,
        );
        arrow.await_mode = if is_async {
            AwaitMode::Expression
        } else {
            AwaitMode::Identifier
        };
        arrow.new_target = self.new_target;
        arrow.super_property = self.super_property;
        arrow.super_call = self.super_call;
        arrow.arguments_forbidden = self.arguments_forbidden;
        arrow
    }
}

/// An item that the parser recorded directly in the current scope (or,
/// for functions, the current function): what the cover grammar of an
/// arrow function moves into the arrow's scope.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Recorded {
    /// An identifier occurrence in the current scope.
    Reference(RefId),
    /// A child scope of the current scope.
    Scope(ScopeId),
    /// A child function of the current function.
    Function(FunctionId),
    /// A direct `eval` call of the current function: whether it is in
    /// sloppy mode code, and whether it is in a parameter list.
    Eval { sloppy: bool, in_params: bool },
}

/// A scope that the parser entered: the scope to return to, and the
/// length of [`Parser::recorded`] to cut back to.
#[derive(Clone, Copy, Debug)]
#[must_use]
pub(crate) struct Entered {
    outer: ScopeId,
    mark: usize,
    outer_base: usize,
}

/// How an identifier is used (for the early errors of §13.1.1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum IdentUse {
    /// An `IdentifierReference` or a label.
    Reference,
    /// A `BindingIdentifier` of a `var`, a parameter, a function name or
    /// a catch parameter.
    Binding,
    /// A function name, a class declaration name or a catch parameter:
    /// like `Binding`, but V8 words `arguments` in class initializers as
    /// a strict mode error.
    Name,
    /// A `BindingIdentifier` of `let` or `const`.
    Lexical,
}

/// The parser state.
pub(crate) struct Parser<'a, 'b, U: CodeUnit> {
    lexer: Lexer<'a, U>,
    /// The current token.
    token: Token,
    /// The token after the current one, if the parser looked ahead. The
    /// lexer is positioned after it.
    peeked: Option<Token>,
    /// The end of the previous token.
    prev_end: u32,
    /// The start of the previous token (where V8 marks the "missing )"
    /// family of errors).
    prev_start: u32,
    /// The start of the previous token if it was `await` (for the error
    /// message when a statement does not end after it, as in
    /// `x = await 1`).
    prev_await: Option<u32>,
    /// The limits of the scope analysis (smaller ones in tests).
    limits: analysis::Limits,
    ast: Ast,
    scopes: ScopeTree,
    budget: &'b mut RecursionBudget,
    ctx: Context,
    /// The current scope.
    scope: ScopeId,
    labels: Vec<Label>,
    /// The first label of the chain of labels directly before the
    /// statement being parsed.
    label_chain: Option<usize>,
    // Scratch stacks for building lists (each nested list restores its
    // mark before it returns).
    scratch_exprs: Vec<ExprId>,
    scratch_stmts: Vec<StmtId>,
    scratch_patterns: Vec<PatternId>,
    scratch_properties: Vec<Property>,
    scratch_declarators: Vec<Declarator>,
    scratch_quasis: Vec<TemplateElement>,
    scratch_cases: Vec<SwitchCase>,
    scratch_pattern_properties: Vec<PatternProperty>,
    /// Per element of the parameter list being parsed: the binding mark
    /// before it and its end.
    scratch_param_marks: Vec<(usize, u32)>,
    /// The items recorded in the open scopes (see [`Recorded`]); the items
    /// of a scope are cut off when it closes, so the items after a mark
    /// taken in the current scope all belong to it.
    recorded: Vec<Recorded>,
    /// The length of [`Parser::recorded`] when the current scope was
    /// entered: a statement of the scope starts with no item of an earlier
    /// statement (none of them can move), so each statement cuts the list
    /// back to it.
    scope_base: usize,
    /// The first early error of the current assignment expression that
    /// applies only if it is not converted into a pattern: a
    /// `CoverInitializedName` (`{a = 1}`) or a duplicate `__proto__`.
    cover_error: Option<(u32, &'static str)>,
    /// Array and object literals with a trailing comma after a spread
    /// element: valid literals, but not valid patterns.
    trailing_comma_after_spread: HashSet<ExprId>,
    /// The calls `async(...)` that can be the head of an async arrow
    /// function (§15.9: `async` without escapes and without a line
    /// terminator before `(`), with the offset of the comma after the first
    /// spread argument (`async(...a,)`: a valid call, but not valid
    /// parameters).
    async_heads: HashMap<ExprId, Option<u32>>,
    /// The private names of the classes being parsed, innermost last.
    classes: Vec<classes::PrivateNames>,
    /// The `#name` id of each private name (the lexer gives the name
    /// without `#`).
    private_ids: HashMap<NameId, NameId>,
    /// The state of a module being parsed; `None` for scripts and eval
    /// code.
    module: Option<Box<modules::ModuleState>>,
    /// Whether the code is module code (`await` is reserved in it).
    module_code: bool,
    /// Whether the module's top level contains `await` (`[[HasTLA]]`).
    module_await: bool,
    /// The parse of a `Function` constructor source.
    dynamic: Option<DynamicFunction>,
}

impl<'a, 'b, U: CodeUnit> Parser<'a, 'b, U> {
    fn new(source: &'a [U], budget: &'b mut RecursionBudget, code: CodeKind) -> Self {
        Self::new_part(source, 0, budget, code)
    }

    /// A parser of `source`, the part of a text that starts at offset
    /// `base` ([`Lexer::new_at`]; the parse of one function, ADR 0054).
    fn new_part(
        source: &'a [U],
        base: u32,
        budget: &'b mut RecursionBudget,
        code: CodeKind,
    ) -> Self {
        let (options, kind, scope_kind) = match code {
            CodeKind::Script => (
                LexerOptions::script(),
                FunctionKind::Script,
                ScopeKind::Script,
            ),
            CodeKind::DirectEval => (LexerOptions::script(), FunctionKind::Eval, ScopeKind::Eval),
            CodeKind::IndirectEval => (
                LexerOptions::script(),
                FunctionKind::Script,
                ScopeKind::Eval,
            ),
            CodeKind::Module => (
                LexerOptions::module(),
                FunctionKind::Module,
                ScopeKind::Module,
            ),
        };
        let module = code == CodeKind::Module;
        let lexer = Lexer::new_at(source, base, options, Interner::for_source(source.len()));
        let mut ast = Ast::default();
        let mut scopes = ScopeTree::default();
        scopes.code = code;
        let top = ast.push_function(crate::ast::Function {
            kind,
            is_generator: false,
            is_async: false,
            strict: module,
            is_declaration: false,
            expression_body: false,
            name: None,
            params: List::EMPTY,
            body: List::EMPTY,
            span: crate::ast::Span::new(0, source.len() as u32),
            scope: ScopeId::from_index(0),
            body_scope: ScopeId::from_index(0),
            parent: None,
            outer: crate::ast::OuterContext::default(),
        });
        scopes.add_function();
        let scope = scopes.push_scope(scope_kind, None, top, 0);
        let mut ctx = Context::new(top, kind, module, false, 0);
        if module {
            ctx.await_mode = AwaitMode::Expression;
        }
        Parser {
            lexer,
            token: Token {
                kind: TokenKind::Eof,
                start: 0,
                end: 0,
                newline_before: false,
                escaped: false,
                legacy: Legacy::None,
                value: TokenValue::None,
            },
            peeked: None,
            prev_end: 0,
            prev_start: 0,
            prev_await: None,
            limits: analysis::Limits::DEFAULT,
            ast,
            scopes,
            budget,
            ctx,
            scope,
            labels: Vec::new(),
            label_chain: None,
            scratch_exprs: Vec::new(),
            scratch_stmts: Vec::new(),
            scratch_patterns: Vec::new(),
            scratch_properties: Vec::new(),
            scratch_declarators: Vec::new(),
            scratch_quasis: Vec::new(),
            scratch_cases: Vec::new(),
            scratch_pattern_properties: Vec::new(),
            scratch_param_marks: Vec::new(),
            recorded: Vec::new(),
            scope_base: 0,
            cover_error: None,
            trailing_comma_after_spread: HashSet::default(),
            async_heads: HashMap::default(),
            classes: Vec::new(),
            private_ids: HashMap::default(),
            module: module.then(Box::default),
            module_code: module,
            module_await: false,
            dynamic: None,
        }
    }

    /// `ScriptBody`: the statements up to the end, with the directive
    /// prologue; then the scope analysis.
    fn parse_script(mut self) -> PResult<Script> {
        self.token = self.lexer.next_token(Goal::HashbangOrRegExp)?;
        let body = self.parse_statements(TokenKind::Eof, true)?;
        self.finish(body, None)
    }

    /// The body of eval code with the early errors of its call site
    /// (§19.2.1.1 steps 5 to 11); then the scope analysis.
    fn parse_eval(mut self, context: &EvalContext) -> PResult<Script> {
        if context.direct {
            self.ctx.strict = context.strict;
            self.ctx.new_target = context.in_function;
            self.ctx.super_property = context.in_method;
            self.ctx.super_call = context.in_derived_constructor;
            self.ctx.arguments_forbidden = context.in_class_field_initializer;
            // The caller's private names (§19.2.1.3 step 5): an
            // outermost class frame that declares them.
            let mut frame = classes::PrivateNames::default();
            for name in &context.private_names {
                let id = self.lexer.interner_mut().intern(name.as_str16());
                frame.declare_outer(id);
            }
            self.classes.push(frame);
        }
        // Eval code is a Script source text: it can start with a hashbang
        // comment (§12.5).
        self.token = self.lexer.next_token(Goal::HashbangOrRegExp)?;
        let body = self.parse_statements(TokenKind::Eof, true)?;
        if let Some(frame) = self.classes.pop() {
            self.resolve_private_names(frame)?;
        }
        self.finish(body, None)
    }

    /// The source of a `Function` constructor call (see
    /// [`parse_dynamic_function`]).
    fn parse_dynamic_function(mut self, params_end: u32) -> PResult<Script> {
        self.dynamic = Some(DynamicFunction {
            params_end,
            function: None,
        });
        self.token = self.lexer.next_token(Goal::RegExp)?;
        let body = self.parse_statements(TokenKind::Eof, false)?;
        let function = self.dynamic.and_then(|d| d.function);
        let single = match self.ast.stmts(body) {
            [statement] => match self.ast.stmt(*statement).kind {
                crate::ast::StmtKind::Expr(expr) => match self.ast.expr(expr).kind {
                    crate::ast::ExprKind::Paren(inner) => {
                        let inner = self.ast.expr(inner).kind;
                        matches!(inner, crate::ast::ExprKind::Function(f) if Some(f) == function)
                    }
                    _ => false,
                },
                _ => false,
            },
            _ => false,
        };
        if !single {
            return Err(ParseError::syntax(0, messages::SINGLE_FUNCTION_LITERAL));
        }
        let mut script = self.finish(body, None)?;
        script.dynamic_function = function;
        Ok(script)
    }

    /// Whether the function being parsed is the one of a `Function`
    /// constructor source.
    pub(super) fn in_dynamic_function(&self) -> bool {
        self.dynamic
            .is_some_and(|d| d.function == Some(self.ctx.function))
    }

    /// The check at the end of the parameters of a `Function` constructor
    /// source: the current token must be the `)` at the end of the
    /// parameter text.
    pub(super) fn check_dynamic_params_end(&self) -> PResult<()> {
        match self.dynamic {
            Some(dynamic) if self.token.start != dynamic.params_end => {
                Err(self.dynamic_params_error())
            }
            _ => Ok(()),
        }
    }

    /// The error for parameters of a `Function` constructor source that
    /// end at the current token, which is not the `)` at the end of the
    /// parameter text.
    pub(super) fn dynamic_params_error(&self) -> ParseError {
        let start = self.token.start;
        let end = self.dynamic.map_or(0, |d| d.params_end);
        let message = if start < end {
            messages::ARG_STRING_TERMINATES_EARLY
        } else {
            messages::ARG_STRING_UNEXPECTED_END
        };
        ParseError::syntax(start, message)
    }

    /// Fills in the top-level function, runs the scope analysis and
    /// returns the script.
    fn finish(mut self, body: List<StmtId>, module: Option<ModuleRecord>) -> PResult<Script> {
        let top = self.ctx.function;
        let strict = self.ctx.strict;
        if let Some(function) = self.ast.function_mut(top) {
            function.body = body;
            function.strict = strict;
        }
        let (all, sloppy) = (self.ctx.direct_evals, self.ctx.sloppy_evals);
        if let Some(function) = self.scopes.function_mut(top) {
            function.has_direct_eval = all > 0;
            function.sloppy_body_eval = sloppy > 0;
        }
        analysis::analyze(&self.ast, &mut self.scopes, &self.limits)?;
        Ok(Script {
            ast: self.ast,
            scopes: self.scopes,
            names: self.lexer.into_interner(),
            top,
            module,
            dynamic_function: None,
        })
    }

    /// Runs the scope analysis of a function parsed alone ([`lazy`]) and
    /// returns the script around it.
    fn finish_seeded(mut self, seed: &analysis::Seed<'_>) -> PResult<Script> {
        let top = ScopeId::from_index(0);
        let top_function = self.scopes.scope(top).function;
        analysis::analyze_seeded(&self.ast, &mut self.scopes, &self.limits, Some(seed))?;
        Ok(Script {
            ast: self.ast,
            scopes: self.scopes,
            names: self.lexer.into_interner(),
            top: top_function,
            module: None,
            dynamic_function: None,
        })
    }

    // --- Tokens ---

    /// Moves to the next token.
    fn advance(&mut self) -> PResult<()> {
        self.prev_end = self.token.end;
        self.prev_start = self.token.start;
        self.prev_await = (self.token.kind == TokenKind::Await).then_some(self.token.start);
        self.token = match self.peeked.take() {
            Some(token) => token,
            None => self.lexer.next_token(Goal::Div)?,
        };
        Ok(())
    }

    /// The token after the current one.
    fn peek(&mut self) -> PResult<&Token> {
        if self.peeked.is_none() {
            self.peeked = Some(self.lexer.next_token(Goal::Div)?);
        }
        Ok(self
            .peeked
            .as_ref()
            .expect("the peeked token was just stored"))
    }

    /// Scans the current token again with another goal symbol.
    fn rescan(&mut self, goal: Goal) -> PResult<()> {
        self.peeked = None;
        self.token = self.lexer.rescan(&self.token, goal)?;
        Ok(())
    }

    fn at(&self, kind: TokenKind) -> bool {
        self.token.kind == kind
    }

    /// Consumes the current token if it is `kind`.
    fn eat(&mut self, kind: TokenKind) -> PResult<bool> {
        if self.at(kind) {
            self.advance()?;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    /// Consumes a token of `kind`, or fails with "Unexpected token".
    fn expect(&mut self, kind: TokenKind) -> PResult<()> {
        if self.at(kind) {
            self.advance()
        } else {
            Err(self.unexpected())
        }
    }

    /// Whether the current token is the identifier `name` without escapes.
    fn at_contextual(&self, name: NameId) -> bool {
        self.token.kind == TokenKind::Identifier
            && !self.token.escaped
            && self.token.name() == Some(name)
    }

    /// The end of a statement: `;`, or an inserted semicolon (§12.10)
    /// before `}`, at the end, or after a line terminator.
    fn consume_semicolon(&mut self) -> PResult<()> {
        match self.token.kind {
            TokenKind::Semicolon => self.advance(),
            TokenKind::RBrace | TokenKind::Eof => Ok(()),
            _ if self.token.newline_before => Ok(()),
            _ if self.prev_await.is_some() && self.ctx.await_mode == AwaitMode::Identifier => {
                Err(ParseError::syntax(
                    self.prev_await.unwrap_or(self.token.start),
                    messages::AWAIT_OUTSIDE_ASYNC,
                ))
            }
            _ => Err(self.unexpected()),
        }
    }

    // --- Errors ---

    /// The error for an unexpected current token, worded like V8's.
    fn unexpected(&self) -> ParseError {
        self.unexpected_token(&self.token)
    }

    fn unexpected_token(&self, token: &Token) -> ParseError {
        let message: std::borrow::Cow<'static, str> = match token.kind {
            TokenKind::Eof => messages::UNEXPECTED_END.into(),
            TokenKind::Number | TokenKind::BigInt => messages::UNEXPECTED_NUMBER.into(),
            TokenKind::String => messages::UNEXPECTED_STRING.into(),
            TokenKind::NoSubstitutionTemplate
            | TokenKind::TemplateHead
            | TokenKind::TemplateMiddle
            | TokenKind::TemplateTail => messages::UNEXPECTED_TEMPLATE.into(),
            TokenKind::Identifier => {
                let name = token.name().unwrap_or(names::AWAIT);
                if token.escaped && self.is_reserved_here(name) {
                    messages::ESCAPED_KEYWORD.into()
                } else if self.ctx.strict && is_strict_reserved(name) {
                    messages::UNEXPECTED_STRICT_RESERVED.into()
                } else if matches!(name, names::OF | names::ASYNC | names::GET | names::SET) {
                    // V8 has a token for each of these.
                    messages::unexpected_token(&self.name_text(name)).into()
                } else {
                    messages::unexpected_identifier(&self.name_text(name)).into()
                }
            }
            TokenKind::Yield if self.ctx.strict => messages::UNEXPECTED_STRICT_RESERVED.into(),
            TokenKind::Yield => messages::unexpected_identifier("yield").into(),
            TokenKind::Enum | TokenKind::Await => messages::UNEXPECTED_RESERVED.into(),
            TokenKind::PrivateName => {
                let name = token.name().unwrap_or(names::AWAIT);
                messages::unexpected_identifier(&format!("#{}", self.name_text(name))).into()
            }
            TokenKind::RegExp => "Unexpected regular expression".into(),
            kind => messages::unexpected_token(kind.text()).into(),
        };
        ParseError::syntax(token.start, message)
    }

    /// The error for a property key that is not an identifier, in a
    /// shorthand property: V8 marks the `]` of a computed key.
    fn unexpected_key(&self, key_token: &Token) -> ParseError {
        let mut error = self.unexpected_token(key_token);
        if key_token.kind == TokenKind::LBracket {
            error.offset = self.prev_end.saturating_sub(1);
        }
        error
    }

    /// Whether an identifier with this name is a keyword here, so that an
    /// escaped spelling is an error (§12.7.1): a reserved word, `yield` in
    /// generators and strict mode code, `await` in async code and static
    /// blocks, the strict mode reserved words.
    fn is_reserved_here(&self, name: NameId) -> bool {
        TokenKind::keyword_from_name(name).is_some_and(|keyword| match keyword {
            TokenKind::Yield => self.ctx.generator || self.ctx.strict,
            TokenKind::Await => self.ctx.await_mode != AwaitMode::Identifier,
            _ => true,
        }) || (self.ctx.strict && is_strict_reserved(name))
    }

    fn name_text(&self, name: NameId) -> String {
        self.lexer
            .interner()
            .get(name)
            .map(Str16::to_string_lossy)
            .unwrap_or_default()
    }

    fn redeclared(&self, name: NameId, offset: u32) -> ParseError {
        if name == names::DEFAULT_EXPORT {
            // V8 calls the binding of `export default` `.default`.
            return ParseError::syntax(offset, messages::DEFAULT_EXPORT_REDECLARED);
        }
        ParseError::syntax(offset, messages::already_declared(&self.name_text(name)))
    }

    /// Converts a redeclaration result into the early error.
    fn declared<T>(&self, result: Result<T, Redeclared>, name: NameId, offset: u32) -> PResult<T> {
        result.map_err(|Redeclared| self.redeclared(name, offset))
    }

    // --- Recursion budget ---

    /// Charges one recursive level.
    fn enter(&mut self) -> PResult<()> {
        self.charge(LEVEL_WEIGHT)
    }

    fn leave(&mut self) {
        self.budget.leave(LEVEL_WEIGHT);
    }

    /// Charges a small recursive level (unary operators, `new`, `**`).
    fn enter_small(&mut self) -> PResult<()> {
        self.charge(SMALL_WEIGHT)
    }

    fn leave_small(&mut self) {
        self.budget.leave(SMALL_WEIGHT);
    }

    fn charge(&mut self, weight: u32) -> PResult<()> {
        self.budget
            .enter(weight)
            .map_err(|_| ParseError::too_deep(self.token.start))
    }

    // --- Identifiers (§13.1) ---

    /// Checks the current token as an identifier used as `usage` and
    /// returns its name. Does not advance.
    fn check_identifier(&self, usage: IdentUse) -> PResult<NameId> {
        self.check_identifier_token(&self.token, usage)
    }

    /// Checks `token` as an identifier used as `usage`.
    fn check_identifier_token(&self, token: &Token, usage: IdentUse) -> PResult<NameId> {
        let (name, escaped) = match token.kind {
            TokenKind::Identifier => (token.name().unwrap_or(names::AWAIT), token.escaped),
            TokenKind::Yield => (names::YIELD, false),
            TokenKind::Await => (names::AWAIT, false),
            _ => return Err(self.unexpected_token(token)),
        };
        let error = |message: &'static str| Err(ParseError::syntax(token.start, message));
        if escaped
            && let Some(keyword) = TokenKind::keyword_from_name(name)
            && !matches!(keyword, TokenKind::Yield | TokenKind::Await)
        {
            return error(messages::ESCAPED_KEYWORD);
        }
        if name == names::AWAIT && self.ctx.await_mode != AwaitMode::Identifier {
            // V8 words an escaped `await` reference in async code like the
            // other escaped keywords.
            if escaped
                && usage == IdentUse::Reference
                && self.ctx.await_mode == AwaitMode::Expression
            {
                return error(messages::ESCAPED_KEYWORD);
            }
            return error(messages::UNEXPECTED_RESERVED);
        }
        // V8 words an escaped `yield` like the plain one.
        if escaped && name != names::YIELD && self.is_reserved_here(name) {
            return error(messages::ESCAPED_KEYWORD);
        }
        if self.ctx.strict && is_strict_reserved(name) {
            return error(messages::UNEXPECTED_STRICT_RESERVED);
        }
        if name == names::YIELD && self.ctx.generator {
            return Err(ParseError::syntax(
                token.start,
                messages::unexpected_identifier("yield"),
            ));
        }
        if name == names::ARGUMENTS && self.ctx.arguments_forbidden {
            // `ContainsArguments` (§15.7.1); V8 also reports most
            // bindings so, but not the names.
            if usage == IdentUse::Name {
                return error(messages::UNEXPECTED_EVAL_OR_ARGUMENTS);
            }
            return error(messages::ARGUMENTS_IN_CLASS_INIT);
        }
        if usage != IdentUse::Reference && self.ctx.strict && is_eval_or_arguments(name) {
            return error(messages::UNEXPECTED_EVAL_OR_ARGUMENTS);
        }
        if usage == IdentUse::Lexical && name == names::LET {
            return error(messages::LET_IN_LEXICAL);
        }
        Ok(name)
    }

    /// Whether the current token can be an identifier (before the checks
    /// of [`Parser::check_identifier`]).
    fn at_identifier(&self) -> bool {
        matches!(
            self.token.kind,
            TokenKind::Identifier | TokenKind::Yield | TokenKind::Await
        )
    }

    /// Records an identifier occurrence in the current scope.
    fn reference(&mut self, name: NameId, offset: u32, declaration: bool) -> Ident {
        let reference = self
            .scopes
            .push_reference(name, self.scope, offset, declaration);
        self.recorded.push(Recorded::Reference(reference));
        Ident { name, reference }
    }

    /// Creates a scope of the current function below `parent`.
    fn new_scope(&mut self, kind: ScopeKind, parent: ScopeId, start: u32) -> ScopeId {
        self.new_scope_of(kind, parent, self.ctx.function, start)
    }

    /// Creates a scope of `function` below `parent`; records it if it is
    /// a child of the current scope.
    fn new_scope_of(
        &mut self,
        kind: ScopeKind,
        parent: ScopeId,
        function: FunctionId,
        start: u32,
    ) -> ScopeId {
        let scope = self.scopes.push_scope(kind, Some(parent), function, start);
        if parent == self.scope {
            self.recorded.push(Recorded::Scope(scope));
        }
        scope
    }

    /// Makes `scope` current, until [`Parser::leave_scope`].
    fn enter_scope(&mut self, scope: ScopeId) -> Entered {
        let mark = self.recorded.len();
        Entered {
            outer: std::mem::replace(&mut self.scope, scope),
            mark,
            outer_base: std::mem::replace(&mut self.scope_base, mark),
        }
    }

    /// Closes the current scope and returns to the one before it.
    fn leave_scope(&mut self, entered: Entered) {
        self.scopes.close_scope(self.scope);
        self.recorded.truncate(entered.mark);
        self.scope = entered.outer;
        self.scope_base = entered.outer_base;
    }

    /// Opens a scope inside the current one and makes it current, until
    /// [`Parser::leave_scope`].
    fn open_scope(&mut self, kind: ScopeKind, start: u32) -> Entered {
        let scope = self.new_scope(kind, self.scope, start);
        self.enter_scope(scope)
    }

    /// Checks a literal token against the strict mode rules for Annex B
    /// numeric and string forms.
    fn check_legacy(&self, token: &Token) -> PResult<()> {
        if !self.ctx.strict {
            return Ok(());
        }
        legacy_error(token.legacy).map_or(Ok(()), |message| {
            let offset = self.legacy_offset(token.start, token.end, token.legacy);
            Err(ParseError::syntax(offset, message))
        })
    }

    /// Where V8 marks a legacy string escape: the digit after the
    /// backslash of an octal escape, the backslash of `\8` and `\9`. The
    /// start of the token for the other legacy forms.
    pub(super) fn legacy_offset(&self, start: u32, end: u32, legacy: Legacy) -> u32 {
        if !matches!(legacy, Legacy::OctalEscape | Legacy::EightOrNine) {
            return start;
        }
        let Some(text) = self.lexer.text(start, end) else {
            return start;
        };
        let mut index = 0;
        while let Some(unit) = text.get(index) {
            if unit == 0x5C {
                let offset = start + index as u32;
                match text.get(index + 1) {
                    Some(0x38 | 0x39) => return offset,
                    Some(digit @ 0x30..=0x37)
                        if digit != 0x30
                            || text
                                .get(index + 2)
                                .is_some_and(|u| (0x30..=0x39).contains(&u)) =>
                    {
                        return offset + 1;
                    }
                    _ => {}
                }
                index += 2;
            } else {
                index += 1;
            }
        }
        start
    }
}

/// The strict mode error of an Annex B literal form.
fn legacy_error(legacy: Legacy) -> Option<&'static str> {
    match legacy {
        Legacy::None => None,
        Legacy::OctalInteger => Some(messages::STRICT_OCTAL_LITERAL),
        Legacy::LeadingZeroDecimal => Some(messages::STRICT_LEADING_ZERO),
        Legacy::OctalEscape => Some(messages::STRICT_OCTAL_ESCAPE),
        Legacy::EightOrNine => Some(messages::STRICT_EIGHT_OR_NINE),
    }
}

/// The identifiers that strict mode code reserves (§13.1.1, §12.7.2).
fn is_strict_reserved(name: NameId) -> bool {
    matches!(
        name,
        names::IMPLEMENTS
            | names::INTERFACE
            | names::LET
            | names::PACKAGE
            | names::PRIVATE
            | names::PROTECTED
            | names::PUBLIC
            | names::STATIC
            | names::YIELD
    )
}

/// `eval` and `arguments`, which strict mode code cannot bind or assign.
fn is_eval_or_arguments(name: NameId) -> bool {
    name == names::EVAL || name == names::ARGUMENTS
}
