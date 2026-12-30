use super::ScalarExpression;
use super::{DslError, Location, Token, TokenKind, tokenize_dsl};

#[derive(Clone, Debug, PartialEq)]
pub struct SurfaceRef {
    pub name: String,
    pub loc: Location,
}

#[derive(Clone, Debug, PartialEq)]
pub enum DslValue {
    Function(Box<ScalarExpression>),
    Number(f64),
    String(String),
    Bool(bool),
    Array {
        values: Vec<DslValue>,
        loc: Location,
    },
    Surface(SurfaceRef),
    Vector {
        width: usize,
        values: Vec<DslValue>,
        loc: Location,
    },
    Identifier {
        name: String,
        loc: Location,
    },
    Unary {
        operator: String,
        argument: Box<DslValue>,
        loc: Location,
    },
    Binary {
        operator: String,
        left: Box<DslValue>,
        right: Box<DslValue>,
        loc: Location,
    },
    Call(Box<DslCall>),
    Chain(Box<DslChain>),
}

#[derive(Clone, Debug, PartialEq)]
pub struct DslArgument {
    pub name: Option<String>,
    pub value: DslValue,
    pub loc: Location,
    pub(crate) let_id_origin: Option<usize>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DslCall {
    pub name: String,
    pub args: Vec<DslArgument>,
    pub arg_mode: Option<String>,
    pub namespace: Option<String>,
    pub loc: Location,
}

#[derive(Clone, Debug, PartialEq)]
pub enum DslChainElement {
    Control(DslControl),
    Call(DslCall),
    Subchain(DslSubchain),
    Maybe {
        probability: Box<DslValue>,
        body: Vec<PartItem>,
        loc: Location,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub enum DslControl {
    If(Vec<Branch>),
    Break,
    Continue,
    Return(Option<DslValue>),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Branch {
    pub condition: Option<DslValue>,
    pub body: Vec<PartItem>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DslSubchain {
    pub name: Option<String>,
    pub id: Option<String>,
    pub body: Vec<DslCall>,
    pub loc: Location,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DslChain {
    pub calls: Vec<DslChainElement>,
    pub loc: Location,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DslBinding {
    pub name: String,
    pub value: DslValue,
    pub loc: Location,
    // Statement order (upstream 9cc041d0): the number of chain statements
    // written before this `let`. A chain sees only the lets declared at or
    // before its own statement index.
    pub plan_index: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShadersPragma {
    pub version: String,
    pub precision: String,
    pub loc: Location,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DslPart {
    pub name: String,
    pub body: Vec<PartItem>,
    pub loc: Location,
    pub plan_index: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub enum PartItem {
    Let(DslBinding),
    Chain(DslChain),
    Tail(DslChain),
}

#[derive(Clone, Debug, PartialEq)]
pub struct DslProgram {
    pub search: Vec<String>,
    pub shaders: Option<ShadersPragma>,
    pub seed: Option<u32>,
    pub gamut: Option<&'static str>,
    pub migration: Option<u32>,
    pub parts: Vec<DslPart>,
    pub bindings: Vec<DslBinding>,
    pub chains: Vec<DslChain>,
    pub render: Option<SurfaceRef>,
    pub loc: Location,
}

pub fn parse_dsl(source: &str, source_name: &str) -> Result<DslProgram, DslError> {
    Parser::new(tokenize_dsl(source, source_name)?).parse_program()
}

// The 2.x reference bounds a run of unary signs at 512 when the expression
// sits inside a call argument and at 513 in a statement-level expression. The
// parser counts the enclosing call arguments it is in, so one more than the
// limit anywhere in a run is rejected at that sign.
const UNARY_LIMIT: usize = 512;

struct Parser {
    tokens: Vec<Token>,
    current: usize,
    // Enclosing call arguments: an argument list adds one level for each value
    // it parses. A statement starts at zero, so independent expressions in one
    // program keep their own budget.
    call_depth: usize,
    // The token index a positional `scene(...)` member value starts at. Only a
    // call whose name is that very token is the direct scene node, so a call
    // nested inside the marked value (`scene([scatter(...)])`) starts later and
    // does not inherit the node form. See `scene_node_scatter`.
    scene_member_at: Option<usize>,
}

impl Parser {
    fn new(tokens: Vec<Token>) -> Self {
        Self {
            tokens,
            current: 0,
            call_depth: 0,
            scene_member_at: None,
        }
    }
    fn peek(&self, offset: usize) -> &Token {
        &self.tokens[(self.current + offset).min(self.tokens.len() - 1)]
    }
    fn at_end(&self) -> bool {
        self.peek(0).kind == TokenKind::Eof
    }
    fn check(&self, lexeme: &str) -> bool {
        // A string token's lexeme is its content, so a string never matches
        // punctuation, an operator or a keyword: `text(")")` holds the string ")".
        self.peek(0).kind != TokenKind::String && self.peek(0).lexeme == lexeme
    }
    fn take_if(&mut self, lexemes: &[&str]) -> bool {
        if self.peek(0).kind == TokenKind::String
            || !lexemes.contains(&self.peek(0).lexeme.as_str())
        {
            return false;
        }
        self.current += 1;
        true
    }
    fn is_punctuation(&self, lexeme: &str) -> bool {
        self.peek(0).kind == TokenKind::Punctuation && self.peek(0).lexeme == lexeme
    }
    fn at_subchain(&self) -> bool {
        self.peek(0).kind == TokenKind::Keyword && self.peek(0).lexeme == "subchain"
    }
    fn consume(&mut self, lexeme: &str, message: impl Into<String>) -> Result<Token, DslError> {
        if !self.check(lexeme) {
            return Err(DslError::new(message, &self.peek(0).location()));
        }
        let token = self.peek(0).clone();
        self.current += 1;
        Ok(token)
    }
    fn identifier(&mut self, message: &str) -> Result<Token, DslError> {
        if self.peek(0).kind != TokenKind::Identifier {
            return Err(DslError::new(message, &self.peek(0).location()));
        }
        let token = self.peek(0).clone();
        self.current += 1;
        Ok(token)
    }
    fn at_directive(&self, name: &str) -> bool {
        let start = self.peek(0);
        if start.kind != TokenKind::Identifier || start.lexeme != name {
            return false;
        }
        let next = self.peek(1);
        !(next.kind == TokenKind::Punctuation && (next.lexeme == "(" || next.lexeme == "."))
    }
    fn is_valid_shaders_1x_version(version: &str) -> bool {
        let parts: Vec<&str> = version.split('.').collect();
        if parts.is_empty() || parts.len() > 3 || parts[0] != "1" {
            return false;
        }
        parts[1..].iter().all(|p| {
            !p.is_empty()
                && p.chars().all(|c| c.is_ascii_digit())
                && (*p == "0" || !p.starts_with('0'))
        })
    }
    fn parse_shaders_pragma(
        &mut self,
        program: &DslProgram,
    ) -> Result<Option<ShadersPragma>, DslError> {
        if !self.at_directive("shaders") {
            return Ok(None);
        }
        let start = self.peek(0).clone();
        self.current += 1;
        if program.shaders.is_some() {
            return Err(DslError::new(
                "P014: Only one shaders directive is allowed per program",
                &start.location(),
            ));
        }
        if !program.chains.is_empty()
            || !program.bindings.is_empty()
            || !program.parts.is_empty()
            || program.render.is_some()
        {
            return Err(DslError::new(
                "P014: 'shaders' directive must appear before other statements",
                &start.location(),
            ));
        }
        if program.search.is_empty() {
            return Err(DslError::new(
                "P014: 'shaders' directive must follow the search directive",
                &start.location(),
            ));
        }
        let first = self.peek(0).clone();
        if first.kind != TokenKind::Number || first.line != start.line {
            return Err(DslError::new(
                "P014: The shaders version must be a 1.x version (1, 1.0, or 1.0.353)",
                &first.location(),
            ));
        }
        let mut prev = first.clone();
        self.current += 1;
        let mut version = prev.lexeme.clone();
        while self.peek(0).kind == TokenKind::Number
            && self.peek(0).lexeme.starts_with('.')
            && self.peek(0).line == prev.line
            && self.peek(0).column == prev.column + prev.lexeme.len()
        {
            prev = self.peek(0).clone();
            self.current += 1;
            version.push_str(&prev.lexeme);
        }
        let trailing = self.peek(0).clone();
        if trailing.line == start.line
            && trailing.kind != TokenKind::Eof
            && !(trailing.kind == TokenKind::Punctuation && trailing.lexeme == ";")
        {
            return Err(DslError::new(
                format!(
                    "P014: Unexpected token '{}' in shaders directive",
                    trailing.lexeme
                ),
                &trailing.location(),
            ));
        }
        if !Self::is_valid_shaders_1x_version(&version) {
            return Err(DslError::new(
                format!(
                    "P014: The shaders version '{version}' must be a 1.x version (1, 1.0, or 1.0.353)"
                ),
                &first.location(),
            ));
        }
        let precision = match version.split('.').count() {
            1 => "major",
            2 => "minor",
            _ => "patch",
        }
        .to_owned();
        while self.take_if(&[";"]) {}
        Ok(Some(ShadersPragma {
            version,
            precision,
            loc: start.location(),
        }))
    }

    fn parse_directive(&mut self, program: &mut DslProgram) -> Result<bool, DslError> {
        let start = self.peek(0);
        let name = start.lexeme.as_str();
        if !self.at_directive(name) {
            return Ok(false);
        }
        let (code, duplicate) = match name {
            "seed" => ("P011", program.seed.is_some()),
            "gamut" => ("P012", program.gamut.is_some()),
            "migration" => ("P013", program.migration.is_some()),
            _ => return Ok(false),
        };
        if duplicate {
            return Err(DslError::new(
                format!("{code}: Only one {name} directive is allowed per program"),
                &start.location(),
            ));
        }
        if !program.chains.is_empty()
            || !program.bindings.is_empty()
            || !program.parts.is_empty()
            || program.render.is_some()
        {
            return Err(DslError::new(
                format!("{code}: '{name}' directive must appear before other statements"),
                &start.location(),
            ));
        }
        if program.search.is_empty() {
            return Err(DslError::new(
                format!("{code}: '{name}' directive must follow the search directive"),
                &start.location(),
            ));
        }
        let value = self.peek(1);
        if name == "gamut" {
            if value.kind != TokenKind::Identifier || value.lexeme != "p3" {
                return Err(DslError::new(
                    "P012: The gamut must be p3",
                    &value.location(),
                ));
            }
            program.gamut = Some("p3");
        } else {
            let number = if value.kind == TokenKind::Number
                && value.lexeme.bytes().all(|b| b.is_ascii_digit())
            {
                value.lexeme.parse::<u32>().ok()
            } else {
                None
            };
            if name == "seed" {
                program.seed = Some(number.ok_or_else(|| {
                    DslError::new(
                        "P011: The seed must be a whole number from 0 to 4294967295",
                        &value.location(),
                    )
                })?);
            } else {
                program.migration = Some(number.filter(|n| *n > 0).ok_or_else(|| {
                    DslError::new(
                        "P013: The migration revision must be a whole number from 1 to 4294967295",
                        &value.location(),
                    )
                })?);
            }
        }
        self.current += 2;
        Ok(true)
    }

    fn at_search(&self) -> bool {
        if self.peek(0).kind == TokenKind::Identifier && self.peek(0).lexeme == "search" {
            return true;
        }
        if self.peek(0).lexeme != "search" {
            return false;
        }
        // `search(...)` or `search.x` is a call on a binding named search.
        let next = self.peek(1);
        !(next.kind == TokenKind::Punctuation && (next.lexeme == "(" || next.lexeme == "."))
    }

    fn parse_search(&mut self, program: &mut DslProgram) -> Result<(), DslError> {
        let start = self.peek(0).clone();
        self.current += 1;
        if !program.search.is_empty() {
            return Err(DslError::new(
                "P004: Only one search directive is allowed per program",
                &start.location(),
            ));
        }
        if !program.chains.is_empty()
            || !program.bindings.is_empty()
            || !program.parts.is_empty()
            || program.render.is_some()
        {
            return Err(DslError::new(
                "P004: search directive must appear before other statements",
                &start.location(),
            ));
        }
        loop {
            let token = self.peek(0).clone();
            let namespace = token.kind == TokenKind::Identifier
                || (token.kind == TokenKind::Keyword && token.lexeme == "render");
            // A namespace list is one line: reaching the next line, a comma
            // with nothing after it, a name outside the published catalog, or
            // the end of input leaves the slot empty rather than adopting the
            // next statement's first identifier.
            if !namespace || token.line != start.line || !is_search_namespace(&token.lexeme) {
                return Err(DslError::new(
                    format!(
                        "P004: Invalid namespace '{}' in search directive",
                        token.lexeme
                    ),
                    &token.location(),
                ));
            }
            self.current += 1;
            program.search.push(token.lexeme);
            if !self.take_if(&[","]) {
                break;
            }
        }
        self.take_if(&[";"]);
        Ok(())
    }

    fn parse_program(mut self) -> Result<DslProgram, DslError> {
        let loc = self.peek(0).location();
        let mut program = DslProgram {
            search: Vec::new(),
            shaders: None,
            seed: None,
            gamut: None,
            migration: None,
            parts: Vec::new(),
            bindings: Vec::new(),
            chains: Vec::new(),
            render: None,
            loc,
        };
        while self.take_if(&[";"]) {}
        if self.at_directive("shaders") {
            self.parse_shaders_pragma(&program)?;
        }
        if self.at_search() {
            self.parse_search(&mut program)?;
        }
        while !self.at_end() {
            if self.take_if(&[";"]) {
                continue;
            }
            if self.at_directive("shaders") {
                program.shaders = self.parse_shaders_pragma(&program)?;
                continue;
            }
            if self.parse_directive(&mut program)? {
                continue;
            }
            if self.at_search() {
                self.parse_search(&mut program)?;
                continue;
            }
            if self.check("part")
                && self.peek(1).kind == TokenKind::Identifier
                && self.peek(2).lexeme == "{"
            {
                program.parts.push(self.parse_part(program.chains.len())?);
                continue;
            }
            if self.take_if(&["let"]) {
                let start = self.tokens[self.current - 1].location();
                let mut binding = self.parse_binding(start, false)?;
                // Statement order (upstream 9cc041d0): a let's planIndex is
                // the number of chain statements written before it; a chain
                // sees only the lets declared at or before its own index.
                binding.plan_index = program.chains.len();
                program.bindings.push(binding);
            } else if self.take_if(&["render"]) {
                let start = self.tokens[self.current - 1].location();
                self.consume("(", "Expected \"(\"")?;
                let mut surface = self.parse_surface()?;
                surface.loc = start;
                self.consume(")", "Expected \")\"")?;
                program.render = Some(surface);
                // Render is the final statement: only trailing semicolons may
                // follow it. A second render is rejected by this same check.
                while self.take_if(&[";"]) {}
                if !self.at_end() {
                    return Err(DslError::new(
                        "Expected end of input",
                        &self.peek(0).location(),
                    ));
                }
                break;
            } else {
                program.chains.push(self.parse_statement()?);
                self.take_if(&[";"]);
            }
        }
        Ok(program)
    }
    fn parse_part(&mut self, plan_index: usize) -> Result<DslPart, DslError> {
        let loc = self.consume("part", "Expected part")?.location();
        let name = self.identifier("Expected a part name")?.lexeme;
        let body = self.parse_block(true)?;
        Ok(DslPart {
            name,
            loc,
            body,
            plan_index,
        })
    }

    fn parse_block(&mut self, tails: bool) -> Result<Vec<PartItem>, DslError> {
        self.consume("{", "Expected '{'")?;
        let mut body = Vec::new();
        while !self.take_if(&["}"]) {
            if self.at_end() {
                return Err(DslError::new("Expected '}'", &self.peek(0).location()));
            }
            if self.take_if(&[";"]) {
                continue;
            }
            if self.take_if(&["let"]) {
                let start = self.tokens[self.current - 1].location();
                body.push(PartItem::Let(self.parse_binding(start, tails)?));
            } else if tails && (self.take_if(&["."]) || self.at_maybe_tail()) {
                body.push(PartItem::Tail(self.parse_chain(true)?));
            } else {
                body.push(PartItem::Chain(self.parse_statement()?));
            }
        }
        Ok(body)
    }

    fn parse_binding(&mut self, loc: Location, in_block: bool) -> Result<DslBinding, DslError> {
        let name = self.identifier("Expected binding name after let")?;
        self.consume("=", "Expected \"=\"")?;
        let value = if self.peek(0).kind == TokenKind::Identifier
            && self.peek(1).lexeme == "("
            && !super::draws::is_random(&self.peek(0).lexeme)
            && !matches!(self.peek(0).lexeme.as_str(), "vec2" | "vec3" | "vec4")
        {
            let first = self.parse_call()?;
            if self.expression_dot(in_block) {
                self.parse_expression_chain(first, in_block)?
            } else {
                DslValue::Call(Box::new(first))
            }
        } else {
            self.parse_value_expression(0)?
        };
        self.take_if(&[";"]);
        Ok(DslBinding {
            name: name.lexeme,
            value,
            loc,
            // parse_program sets this from the chain count at the `let`.
            plan_index: 0,
        })
    }
    fn at_maybe(&self) -> bool {
        self.check("maybe")
            && self.peek(1).kind == TokenKind::Punctuation
            && self.peek(1).lexeme == "("
    }

    fn at_maybe_tail(&self) -> bool {
        if !self.at_maybe() {
            return false;
        }
        let mut depth = 0usize;
        for (index, token) in self.tokens.iter().enumerate().skip(self.current + 1) {
            if token.kind != TokenKind::Punctuation {
                continue;
            }
            match token.lexeme.as_str() {
                "(" => depth += 1,
                ")" => {
                    depth -= 1;
                    if depth == 0 {
                        return self.tokens.get(index + 1).is_some_and(|t| t.lexeme == "{")
                            && self.tokens.get(index + 2).is_some_and(|t| t.lexeme == ".");
                    }
                }
                _ => {}
            }
        }
        false
    }

    fn parse_maybe(&mut self, tail: bool) -> Result<DslChainElement, DslError> {
        let loc = self.consume("maybe", "Expected maybe")?.location();
        self.consume("(", "Expected '('")?;
        let probability = Box::new(self.parse_value_expression(0)?);
        self.consume(")", "Expected ')'")?;
        let body = self.parse_block(tail)?;
        Ok(DslChainElement::Maybe {
            probability,
            body,
            loc,
        })
    }

    fn parse_statement(&mut self) -> Result<DslChain, DslError> {
        let loc = self.peek(0).location();
        let control = if self.take_if(&["if"]) {
            let mut branches = Vec::new();
            loop {
                self.consume("(", "Expected '(' before the condition")?;
                let condition = Some(self.parse_value_expression(0)?);
                self.consume(")", "Expected ')' after the condition")?;
                branches.push(Branch {
                    condition,
                    body: self.parse_block(false)?,
                });
                if !self.take_if(&["elif"]) {
                    break;
                }
            }
            if self.take_if(&["else"]) {
                branches.push(Branch {
                    condition: None,
                    body: self.parse_block(false)?,
                });
            }
            DslControl::If(branches)
        } else if self.take_if(&["return"]) {
            let value = if self.at_end()
                || self.check(";")
                || self.check("}")
                || matches!(
                    self.peek(0).lexeme.as_str(),
                    "if" | "break" | "continue" | "return" | "let" | "render"
                ) {
                None
            } else {
                Some(self.parse_value_expression(0)?)
            };
            DslControl::Return(value)
        } else if self.take_if(&["break"]) {
            DslControl::Break
        } else if self.take_if(&["continue"]) {
            DslControl::Continue
        } else {
            return self.parse_chain(false);
        };
        Ok(DslChain {
            calls: vec![DslChainElement::Control(control)],
            loc,
        })
    }

    fn parse_chain(&mut self, tail: bool) -> Result<DslChain, DslError> {
        let loc = self.peek(0).location();
        let first = if self.at_maybe() {
            self.parse_maybe(tail)?
        } else if tail && self.at_subchain() {
            DslChainElement::Subchain(self.parse_subchain()?)
        } else {
            DslChainElement::Call(self.parse_call()?)
        };
        let mut calls = vec![first];
        while self.take_if(&["."]) || self.at_maybe_tail() {
            if self.at_maybe() {
                calls.push(self.parse_maybe(true)?);
            } else if self.at_subchain() {
                calls.push(DslChainElement::Subchain(self.parse_subchain()?));
            } else if self.peek(0).lexeme == "write3d" && self.peek(0).kind == TokenKind::Identifier
            {
                calls.push(DslChainElement::Call(self.parse_write3d()?));
            } else {
                calls.push(DslChainElement::Call(self.parse_call()?));
            }
        }
        Ok(DslChain { calls, loc })
    }
    // parseWriteId allows one optional _id after the output references.
    // An extra argument leaves its comma where the parser expects ')'.
    fn parse_write_id(&mut self, args: &mut Vec<DslArgument>) -> Result<(), DslError> {
        if self.is_punctuation(",")
            && self.peek(1).kind == TokenKind::Identifier
            && self.peek(1).lexeme == "_id"
            && self.peek(2).lexeme == ":"
        {
            self.current += 3;
            let loc = self.peek(0).location();
            args.push(DslArgument {
                name: Some("_id".into()),
                value: self.parse_value_expression(0)?,
                loc,
                let_id_origin: None,
            });
        }
        if self.is_punctuation(",") {
            let loc = self.peek(0).location();
            return Err(DslError::new(
                format!("P002: Expect ')' at line {} col {}", loc.line, loc.column),
                &loc,
            ));
        }
        Ok(())
    }

    // Port of upstream parseWriteCall for write3d: two positional references, a
    // volume and a geometry (`write3d(vol0, geo0)`), each an identifier or a surface.
    fn parse_write3d(&mut self) -> Result<DslCall, DslError> {
        let name = self.identifier("Expected effect or IO function name")?;
        self.consume("(", "Expected \"(\"")?;
        let reference = |parser: &mut Self| -> Result<DslValue, DslError> {
            let token = parser.peek(0).clone();
            if token.kind == TokenKind::Surface {
                return parser.parse_surface().map(DslValue::Surface);
            }
            if token.kind != TokenKind::Identifier {
                return Err(DslError::new(
                    "Expected surface reference",
                    &token.location(),
                ));
            }
            parser.current += 1;
            let loc = token.location();
            Ok(DslValue::Identifier {
                name: token.lexeme,
                loc,
            })
        };
        let volume_loc = self.peek(0).location();
        let volume = reference(self)?;
        self.consume(",", "Expected \",\"")?;
        let geometry_loc = self.peek(0).location();
        let geometry = reference(self)?;
        let mut args = vec![
            DslArgument {
                name: None,
                value: volume,
                loc: volume_loc,
                let_id_origin: None,
            },
            DslArgument {
                name: None,
                value: geometry,
                loc: geometry_loc,
                let_id_origin: None,
            },
        ];
        self.parse_write_id(&mut args)?;
        self.consume(")", "Expected \")\"")?;
        let loc = name.location();
        Ok(DslCall {
            name: "write3d".into(),
            args,
            arg_mode: Some("positional".into()),
            namespace: None,
            loc,
        })
    }
    // Port of upstream parseSubchainCall: `subchain(name: "...", id: "...") { .a() .b() }`.
    // A single leading string is shorthand for `name`. Unknown keys, duplicate keys and
    // a missing ',' between keys are upstream warnings (P008-P010): the program still
    // compiles, an unknown key's value is discarded and the last duplicate wins. The
    // body holds one or more '.'-prefixed calls and cannot hold write(), write3d() or
    // another subchain, which upstream's lexer reserves as keywords.
    fn parse_subchain(&mut self) -> Result<DslSubchain, DslError> {
        let start = self.tokens[self.current].clone();
        self.current += 1;
        self.consume("(", "Expected \"(\"")?;
        let mut name: Option<String> = None;
        let mut id: Option<String> = None;
        if self.peek(0).kind == TokenKind::String {
            name = self.tokens[self.current].string_value.clone();
            self.current += 1;
        } else {
            while self.peek(0).kind == TokenKind::Identifier && self.peek(1).lexeme == ":" {
                let key = self.identifier("Expected identifier")?.lexeme;
                self.consume(":", "Expected \":\"")?;
                // A key takes a string value only. A missing or non-string value is
                // reported where the ')' was expected, so `subchain(name: 2)` and
                // `subchain(name: )` both fail instead of dropping the key.
                if self.peek(0).kind != TokenKind::String {
                    return Err(DslError::new("Expected \")\"", &self.peek(0).location()));
                }
                let value = self.tokens[self.current].string_value.clone();
                self.current += 1;
                if key == "name" {
                    name = value;
                } else if key == "id" {
                    id = value;
                }
                self.take_if(&[","]);
            }
        }
        self.consume(")", "Expected \")\"")?;
        self.consume("{", "Expected \"{\"")?;
        // The body holds at least one element, so an empty block fails on its
        // missing '.'.
        let mut body = Vec::new();
        loop {
            self.consume(".", "Expected \".\"")?;
            let call = self.parse_call()?;
            if call.name == "write" || call.name == "write3d" {
                return Err(DslError::new(
                    "Expected effect or IO function name",
                    &call.loc,
                ));
            }
            body.push(call);
            if self.check("}") {
                break;
            }
        }
        self.consume("}", "Expected \"}\"")?;
        Ok(DslSubchain {
            name,
            id,
            body,
            loc: start.location(),
        })
    }
    // Only a dot at the top level of a part binding can begin a new tail.
    fn expression_dot(&self, part_binding: bool) -> bool {
        self.is_punctuation(".")
            && (!part_binding || self.peek(0).line == self.tokens[self.current - 1].line)
    }

    // A chain in a value position (upstream parseChain in its 'expression' context).
    // It may hold subchain blocks, and it cannot hold write() or write3d().
    fn parse_expression_chain(
        &mut self,
        first: DslCall,
        part_binding: bool,
    ) -> Result<DslValue, DslError> {
        let loc = first.loc.clone();
        let mut calls = vec![DslChainElement::Call(first)];
        while self.expression_dot(part_binding) {
            self.current += 1;
            if self.at_maybe() {
                calls.push(self.parse_maybe(true)?);
                continue;
            }
            if self.at_subchain() {
                calls.push(DslChainElement::Subchain(self.parse_subchain()?));
                continue;
            }
            let call = self.parse_call()?;
            // Upstream allows write() and write3d() only in statement context.
            if call.name == "write" || call.name == "write3d" {
                return Err(DslError::new(
                    "Expected effect or IO function name",
                    &call.loc,
                ));
            }
            calls.push(DslChainElement::Call(call));
        }
        Ok(DslValue::Chain(Box::new(DslChain { calls, loc })))
    }
    // A positional call that ends an otherwise named list: `echo(copies: 2,
    // mesh("box"))`. Only `echo()`, `iterate()` and the scene node
    // `scatter(layout: "cloud", count: 3, mesh("box"))` keep a subject after
    // their named parameters, so only those three shapes may end a named list
    // with one, and no other effect inherits the relaxation: `noise(scaleX: 2,
    // grain(amount: 1))` is still refused. Only a call can be a subject and only
    // after the list has settled on named form, so a leading subject, a scalar
    // and a second trailing call all still fail. The call's own arguments are
    // not peeked.
    //
    // `scatter` is the one name with two grammar positions: as a 2D filter chain
    // member (`.scatter(radius: 2)`) its radius is an ordinary argument and its
    // list does not relax, so the node form needs `scene_node`: the call starts
    // its enclosing `scene(...)` member value (`scene_node_scatter`). A bare
    // `scatter(layout: "cloud", count: 3, mesh("box"))` outside `scene(...)`
    // therefore stays a mixed list and is refused.
    fn trailing_subject(&self, name: &str, mode: Option<&str>, scene_node: bool) -> bool {
        (matches!(name, "echo" | "iterate") || (name == "scatter" && scene_node))
            && mode == Some("named")
            && self.peek(0).kind == TokenKind::Identifier
            && self.peek(1).lexeme == "("
    }
    // Whether the call named at `at` is the value its enclosing `scene(...)`
    // member list starts with. The mark is one token index, so only the value
    // itself is a node: a call nested deeper (`scene(foo(bar: 1, mesh("box")))`
    // or `scene([scatter(...)])`) starts at another index and keeps the plain
    // rule.
    fn scene_node_scatter(&self, at: usize) -> bool {
        self.scene_member_at == Some(at)
    }
    fn parse_call(&mut self) -> Result<DslCall, DslError> {
        // The index of this call's name token, remembered before the name is
        // consumed: it is the position a `scene(...)` member mark is taken at.
        let call_at = self.current;
        let name = self.identifier("Expected effect or IO function name")?;
        self.consume("(", "Expected \"(\"")?;
        let mut args = Vec::new();
        let mut mode: Option<String> = None;
        let mut pick_seed = false;
        // A use takes its target by position and its overrides by name.
        let allow_mixed = matches!(name.lexeme.as_str(), "midi" | "audio" | "use");
        if !self.check(")") {
            // Each argument list is one enclosing context for the unary budget.
            self.call_depth += 1;
            loop {
                // An empty argument has no value: a leading comma (`f(,)`) or two
                // commas in a row (`f(a,,b)`).
                if self.is_punctuation(",") {
                    return Err(DslError::new(
                        "Expected DSL value",
                        &self.peek(0).location(),
                    ));
                }
                let is_named =
                    self.peek(0).kind == TokenKind::Identifier && self.peek(1).lexeme == ":";
                if name.lexeme == "write" && is_named {
                    return Err(DslError::new(
                        "write() requires an explicit surface reference",
                        &self.peek(0).location(),
                    ));
                }
                let next_mode = if is_named { "named" } else { "positional" };
                let metadata = is_named
                    && ((super::draws::is_random(&name.lexeme) && self.check("seed"))
                        || (matches!(name.lexeme.as_str(), "read" | "read3d")
                            && matches!(self.peek(0).lexeme.as_str(), "_id" | "_skip")));
                // A pick seed belongs to the draw, not to its ordered candidates.
                pick_seed |= name.lexeme == "pick" && metadata;
                // Upstream keeps a trailing subject: `echo(copies: 2, mesh("box"))`
                // puts one positional call after the named parameters instead of
                // naming it, so that call is allowed to end the named form. Any
                // other value still has to match the list's form, and a leading
                // subject (`echo(mesh("box"), copies: 2)`) stays refused.
                let subject = self.trailing_subject(
                    &name.lexeme,
                    mode.as_deref(),
                    self.scene_node_scatter(call_at),
                );
                if mode.as_deref().is_some_and(|mode| mode != next_mode)
                    && !allow_mixed
                    && !metadata
                    && !subject
                    && (!pick_seed || is_named)
                {
                    return Err(DslError::new(
                        "Cannot mix positional and named arguments",
                        &self.peek(0).location(),
                    ));
                }
                mode = Some(if mode.as_deref().is_some_and(|mode| mode != next_mode) {
                    "mixed".into()
                } else {
                    next_mode.into()
                });
                let arg_name = if is_named {
                    let name = self.identifier("Expected identifier")?.lexeme;
                    self.consume(":", "Expected \":\"")?;
                    Some(name)
                } else {
                    None
                };
                let loc = self.peek(0).location();
                // A positional value of `scene(...)` is the scene member. Mark
                // the token index it starts at so the call that value starts
                // with may take a trailing child; the saved mark is restored
                // afterwards, so a nested `scene(...)` does not leak its own.
                let saved_mark = self.scene_member_at;
                if name.lexeme == "scene" && !is_named {
                    self.scene_member_at = Some(self.current);
                }
                let value = self.parse_value_expression(0)?;
                self.scene_member_at = saved_mark;
                if let DslValue::Binary { left, right, .. } = &value {
                    for operand in [left.as_ref(), right.as_ref()] {
                        if let DslValue::Identifier { loc, .. } = operand {
                            return Err(DslError::new("Expected number", loc));
                        }
                    }
                }
                args.push(DslArgument {
                    name: arg_name,
                    value,
                    loc,
                    let_id_origin: None,
                });
                if name.lexeme == "write" {
                    self.parse_write_id(&mut args)?;
                    if args.len() > 1 {
                        mode = Some("mixed".into());
                    }
                    break;
                }
                if !self.take_if(&[","]) {
                    break;
                }
                // 2.x allows a trailing comma: `f(2, 3,)` and `f(scale: 2,)` end
                // the list on the comma, so the ')' after it is not a value slot.
                if self.check(")") {
                    break;
                }
                // An unclosed list wants ')' after its last argument, so at end
                // of input the missing ')' is reported at EOF instead of the
                // comma's column becoming a spurious positional argument.
                if self.peek(0).kind == TokenKind::Eof {
                    return Err(DslError::new("Expected \")\"", &self.peek(0).location()));
                }
            }
            self.call_depth -= 1;
        }
        self.consume(")", "Expected \")\"")?;
        let loc = name.location();
        let call = DslCall {
            name: name.lexeme,
            args,
            arg_mode: mode,
            namespace: None,
            loc,
        };
        Ok(if call.name == "from" {
            self.apply_from_namespace(call)
        } else {
            call
        })
    }

    // Port of upstream transformFromInvocation: `from(namespace, effect(...))` is
    // the effect call, resolved in that one namespace instead of the search order.
    // It takes exactly two positional arguments, an identifier and one call;
    // upstream's read(), read3d(), osc(), midi() and audio() nodes are not Call
    // nodes. Any other from(...) stays a call named `from`, which no namespace
    // defines, so the compiler rejects it as an unknown effect.
    fn apply_from_namespace(&self, call: DslCall) -> DslCall {
        if call.arg_mode.as_deref() != Some("positional") || call.args.len() != 2 {
            return call;
        }
        let [namespace, target] = [call.args[0].value.clone(), call.args[1].value.clone()];
        let inner = match &target {
            DslValue::Chain(chain) if chain.calls.len() == 1 => match &chain.calls[0] {
                DslChainElement::Call(call) => Some(call.clone()),
                DslChainElement::Subchain(_)
                | DslChainElement::Maybe { .. }
                | DslChainElement::Control(_) => None,
            },
            _ => None,
        };
        let namespace_name = match &namespace {
            DslValue::Identifier { name, .. } => Some(name.clone()),
            _ => None,
        };
        if let (Some(namespace), Some(mut inner)) = (namespace_name, inner) {
            if !matches!(inner.name.as_str(), "read" | "read3d" | "write" | "write3d") {
                inner.namespace = Some(namespace);
                return inner;
            }
        }
        call
    }
    fn parse_value_expression(&mut self, minimum: u8) -> Result<DslValue, DslError> {
        let mut left = self.parse_value_unary(self.call_depth)?;
        loop {
            if self.peek(0).kind != TokenKind::Operator {
                break;
            }
            let precedence = match self.peek(0).lexeme.as_str() {
                "+" | "-" => 1,
                "*" | "/" | "%" => 2,
                _ => 0,
            };
            if precedence == 0 || precedence < minimum {
                break;
            }
            let operator = self.peek(0).clone();
            self.current += 1;
            let right = self.parse_value_expression(precedence + 1)?;
            let loc = operator.location();
            left = DslValue::Binary {
                operator: operator.lexeme,
                left: Box::new(left),
                right: Box::new(right),
                loc,
            };
        }
        Ok(left)
    }
    // `context` is the count of enclosing argument-like contexts the expression
    // starts in. One more than the limit at any point is a run too deep.
    fn parse_value_unary(&mut self, context: usize) -> Result<DslValue, DslError> {
        if self.take_if(&["-", "+"]) {
            let operator = self.tokens[self.current - 1].clone();
            let loc = operator.location();
            let argument = if context + 1 > UNARY_LIMIT {
                return Err(DslError::new(
                    format!("Maximum nesting of {UNARY_LIMIT} exceeded"),
                    &loc,
                ));
            } else {
                Box::new(self.parse_value_unary(context + 1)?)
            };
            return Ok(DslValue::Unary {
                operator: operator.lexeme,
                argument,
                loc,
            });
        }
        self.parse_value_primary()
    }
    fn scalar_expression(&mut self, minimum: u8) -> Result<ScalarExpression, DslError> {
        let token = self.peek(0).clone();
        let loc = token.location();
        let mut left = if self.take_if(&["+", "-"]) {
            ScalarExpression::Unary(token.lexeme, Box::new(self.scalar_expression(3)?))
        } else if self.take_if(&["("]) {
            let value = self.scalar_expression(0)?;
            self.consume(")", "Expected ')'")?;
            value
        } else if token.kind == TokenKind::Number {
            self.current += 1;
            ScalarExpression::Number(token.number_value.unwrap())
        } else if self.take_if(&["true", "false"]) {
            ScalarExpression::Bool(token.lexeme == "true")
        } else if token.kind == TokenKind::Identifier {
            self.current += 1;
            let mut name = token.lexeme;
            if name == "resolution" && self.take_if(&["["]) {
                let index = self.peek(0).clone();
                if !matches!(index.number_value, Some(0.0 | 1.0)) {
                    return Err(DslError::new(
                        "Expected resolution index 0 or 1",
                        &index.location(),
                    ));
                }
                self.current += 1;
                self.consume("]", "Expected ']'")?;
                name = format!("resolution[{}]", index.number_value.unwrap());
            } else if self.take_if(&["."]) {
                let member = self.identifier("Expected function member name")?;
                name.push('.');
                name.push_str(&member.lexeme);
            }
            if name.starts_with("Math.") && self.take_if(&["("]) {
                let mut args = Vec::new();
                if !self.check(")") {
                    loop {
                        args.push(self.scalar_expression(0)?);
                        if !self.take_if(&[","]) {
                            break;
                        }
                    }
                }
                self.consume(")", "Expected ')'")?;
                ScalarExpression::Math(name[5..].to_owned(), args)
            } else if name == "Math.PI" {
                ScalarExpression::Number(std::f64::consts::PI)
            } else {
                ScalarExpression::State(name)
            }
        } else {
            return Err(DslError::new("Expected a scalar function expression", &loc));
        };
        while self.peek(0).kind == TokenKind::Operator {
            let op = self.peek(0).lexeme.clone();
            let precedence = match op.as_str() {
                "<" | ">" => 0,
                "+" | "-" => 1,
                "*" | "/" | "%" => 2,
                _ => break,
            };
            if precedence < minimum {
                break;
            }
            self.current += 1;
            let right = self.scalar_expression(precedence + 1)?;
            left = ScalarExpression::Binary(op, Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    fn parse_value_primary(&mut self) -> Result<DslValue, DslError> {
        let token = self.peek(0).clone();
        if self.is_punctuation("(")
            && self.peek(1).kind == TokenKind::Punctuation
            && self.peek(1).lexeme == ")"
            && self.peek(2).kind == TokenKind::Punctuation
            && self.peek(2).lexeme == "=>"
        {
            self.current += 3;
            return Ok(DslValue::Function(Box::new(self.scalar_expression(0)?)));
        }
        if token.kind == TokenKind::Number {
            self.current += 1;
            return Ok(DslValue::Number(token.number_value.unwrap()));
        }
        if token.kind == TokenKind::String {
            self.current += 1;
            return Ok(DslValue::String(token.string_value.unwrap()));
        }
        if matches!(token.lexeme.as_str(), "true" | "false") {
            self.current += 1;
            return Ok(DslValue::Bool(token.lexeme == "true"));
        }
        if token.kind == TokenKind::Color {
            self.current += 1;
            return Ok(DslValue::Array {
                values: parse_color(&token.lexeme)
                    .into_iter()
                    .map(DslValue::Number)
                    .collect(),
                loc: token.location(),
            });
        }
        if token.kind == TokenKind::Surface {
            return self.parse_surface().map(DslValue::Surface);
        }
        if self.take_if(&["["]) {
            let loc = token.location();
            let mut values = Vec::new();
            // Upstream's literal production is `'[' (Value (',' Value)* ','?)? ']'`:
            // a trailing comma closes the list (`[1, 2,]` holds two values), and
            // the loop breaks on `]` only — never on end of input. So a slot with
            // no value (`[,]`, `[1,,2]`) and an unterminated tail (`[`, `[1, 2,`)
            // are reported by the value parser as a missing value, while `[1, 2`
            // runs into whatever follows and names the `]` it wanted.
            while !self.check("]") {
                values.push(self.parse_value_expression(0)?);
                if !self.take_if(&[","]) {
                    break;
                }
            }
            self.consume("]", "Expected \"]\"")?;
            return Ok(DslValue::Array { values, loc });
        }
        if self.take_if(&["("]) {
            let value = self.parse_value_expression(0)?;
            self.consume(")", "Expected \")\"")?;
            return Ok(value);
        }
        if token.kind == TokenKind::Identifier {
            self.current += 1;
            let name = token.lexeme.clone();
            // `Math.PI` is the one numeric constant of upstream's grammar
            // (`NumberExpr ::= Number | 'Math.PI' | ...`).
            if name == "Math"
                && self.is_punctuation(".")
                && self.peek(1).kind == TokenKind::Identifier
                && self.peek(1).lexeme == "PI"
            {
                self.current += 2;
                return Ok(DslValue::Number(std::f64::consts::PI));
            }
            // A one-argument `read3d(vol0)` names a volume or geometry for a
            // parameter, as upstream's validator reads it. With two arguments it
            // starts a chain.
            if name == "read3d" && self.is_punctuation("(") {
                self.current -= 1;
                let call = self.parse_call()?;
                let id_loc = call
                    .args
                    .iter()
                    .rev()
                    .find(|arg| arg.name.as_deref() == Some("_id"))
                    .map(|arg| arg.loc.clone());
                let targets: Vec<&DslArgument> = call
                    .args
                    .iter()
                    .filter(|arg| !matches!(arg.name.as_deref(), Some("_id" | "_skip")))
                    .collect();
                if targets.len() == 1
                    && matches!(&targets[0].value, DslValue::Identifier { .. })
                    && !self.is_punctuation(".")
                {
                    if let Some(loc) = id_loc {
                        return Err(DslError::new(
                            "S001: _id: names a chain element, and a 'read()' or 'read3d()' passed as a value is not one",
                            &loc,
                        ));
                    }
                    return Ok(targets[0].value.clone());
                }
                return self.parse_expression_chain(call, false);
            }
            if name == "read" && self.take_if(&["("]) {
                if self.peek(0).kind == TokenKind::Identifier && self.peek(1).lexeme == ":" {
                    let argument_name = self.identifier("Expected identifier")?;
                    if !matches!(argument_name.lexeme.as_str(), "surface" | "tex") {
                        return Err(DslError::new(
                            "read() surface argument must be named \"surface\" or \"tex\"",
                            &argument_name.location(),
                        ));
                    }
                    self.consume(":", "Expected \":\"")?;
                }
                let surface = self.parse_surface()?;
                let mut extra_args = Vec::new();
                while self.take_if(&[","]) {
                    let arg_name = self.identifier("Expected identifier")?.lexeme;
                    self.consume(":", "Expected \":\"")?;
                    let arg_loc = self.peek(0).location();
                    let value = self.parse_value_expression(0)?;
                    extra_args.push(DslArgument {
                        name: Some(arg_name),
                        value,
                        loc: arg_loc,
                        let_id_origin: None,
                    });
                }
                self.consume(")", "Expected \")\"")?;
                // `read(oN).effect()` in a value position is a chain argument that
                // starts from the surface. A bare `read(oN)` stays a plain surface
                // reference.
                if self.is_punctuation(".") {
                    let mut args = vec![DslArgument {
                        name: None,
                        value: DslValue::Surface(surface.clone()),
                        loc: surface.loc.clone(),
                        let_id_origin: None,
                    }];
                    args.extend(extra_args);
                    let read = DslCall {
                        name: "read".into(),
                        args,
                        arg_mode: Some("positional".into()),
                        namespace: None,
                        loc: token.location(),
                    };
                    return self.parse_expression_chain(read, false);
                }
                if let Some(id_arg) = extra_args
                    .iter()
                    .rev()
                    .find(|arg| arg.name.as_deref() == Some("_id"))
                {
                    return Err(DslError::new(
                        "S001: _id: names a chain element, and a 'read()' or 'read3d()' passed as a value is not one",
                        &id_arg.loc,
                    ));
                }
                return Ok(DslValue::Surface(surface));
            }
            if matches!(name.as_str(), "vec2" | "vec3" | "vec4") && self.take_if(&["("]) {
                let mut values = Vec::new();
                if !self.check(")") {
                    // A vector literal's components are an enclosing call
                    // context, like any other argument list.
                    self.call_depth += 1;
                    loop {
                        values.push(self.parse_value_expression(0)?);
                        if !self.take_if(&[","]) {
                            break;
                        }
                        // 2.x allows a trailing comma here too: `vec3(1, 2, 3,)`
                        // ends the list on the comma, so the ')' after it is not
                        // a value slot and adds no component.
                        if self.check(")") {
                            break;
                        }
                    }
                    self.call_depth -= 1;
                }
                self.consume(")", "Expected \")\"")?;
                return Ok(DslValue::Vector {
                    width: name[3..].parse().unwrap(),
                    values,
                    loc: token.location(),
                });
            }
            // `osc(...)`, `midi(...)` and `audio(...)` are the automation value
            // calls of upstream's parser. Oscillators are offline values. Parse
            // MIDI/audio calls only so the compiler can warn and ignore these
            // unsupported real-time inputs.
            if (matches!(name.as_str(), "osc" | "midi" | "audio") || super::draws::is_random(&name))
                && self.check("(")
            {
                self.current -= 1;
                return Ok(DslValue::Call(Box::new(self.parse_call()?)));
            }
            // Any other call in a value position starts a chain argument
            // (upstream `Expr ::= Chain`), for example `tex: solid(color: #f00)`.
            if self.is_punctuation("(") {
                self.current -= 1;
                let call = self.parse_call()?;
                return self.parse_expression_chain(call, false);
            }
            let mut path = name;
            while !(self.peek(0).line > token.line && self.peek(2).lexeme == "(")
                && self.take_if(&["."])
            {
                let member = if self.peek(0).kind == TokenKind::Surface {
                    let member = self.peek(0).clone();
                    self.current += 1;
                    member
                } else {
                    self.identifier("Expected enum member")?
                };
                path.push('.');
                path.push_str(&member.lexeme);
            }
            return Ok(DslValue::Identifier {
                name: path,
                loc: token.location(),
            });
        }
        Err(DslError::new("Expected DSL value", &token.location()))
    }
    fn parse_surface(&mut self) -> Result<SurfaceRef, DslError> {
        let token = self.peek(0).clone();
        if token.kind != TokenKind::Surface {
            return Err(DslError::new(
                "Expected surface reference",
                &token.location(),
            ));
        }
        self.current += 1;
        if !matches!(
            token.lexeme.as_str(),
            "o0" | "o1" | "o2" | "o3" | "o4" | "o5" | "o6" | "o7"
        ) {
            return Err(DslError::new(
                "Surface reference must be o0 through o7",
                &token.location(),
            ));
        }
        let loc = token.location();
        Ok(SurfaceRef {
            name: token.lexeme,
            loc,
        })
    }
}

// The namespaces published in the 2.x catalog. A `search` list is a closed
// set, so a misspelled name is a directive error rather than a program that
// resolves no effects.
fn is_search_namespace(name: &str) -> bool {
    matches!(
        name,
        "synth"
            | "synth3d"
            | "filter"
            | "filter3d"
            | "mixer"
            | "render"
            | "points"
            | "classicNoisedeck"
    )
}

fn parse_color(lexeme: &str) -> Vec<f64> {
    let mut hex = lexeme[1..].to_string();
    if hex.len() == 3 {
        hex = hex
            .chars()
            .flat_map(|character| [character, character])
            .collect();
    }
    let mut values = [0, 2, 4]
        .into_iter()
        .map(|offset| u8::from_str_radix(&hex[offset..offset + 2], 16).unwrap() as f64 / 255.0)
        .collect::<Vec<_>>();
    if hex.len() == 8 {
        values.push(u8::from_str_radix(&hex[6..8], 16).unwrap() as f64 / 255.0);
    }
    values
}

#[cfg(test)]
mod number_literals_2x_tests {
    use super::super::{compile_dsl, tokenize_dsl};
    use super::parse_dsl;

    fn program(body: &str) -> String {
        format!("search synth, filter\nseed 3\n{body}\nrender(o0)\n")
    }

    // The compiler reports the value it received, so the diagnostic text is the
    // observation that the literal arrived as that exact number.
    fn diagnostics(body: &str) -> Vec<String> {
        compile_dsl(&program(body), "numbers.dsl")
            .expect("value numbers compile")
            .diagnostics
            .into_iter()
            .map(|diagnostic| diagnostic.message)
            .collect()
    }

    #[test]
    fn number_literals_2x_values_and_negatives_reach_the_compiler() {
        // `e` starts an identifier rather than an exponent, so the fraction is
        // the only place a partial value can hide; these reach the compiler.
        assert_eq!(
            diagnostics("noise(scaleX: 0.001).write(o0)"),
            vec![
                "Argument out of range for 'scaleX' in noise() (got 0.001, clamped to 1)"
                    .to_string()
            ]
        );
        assert_eq!(
            diagnostics("noise(scaleX: 250.0).write(o0)"),
            vec![
                "Argument out of range for 'scaleX' in noise() (got 250, clamped to 100)"
                    .to_string()
            ]
        );
        assert_eq!(
            diagnostics("noise(scaleX: -0.001).write(o0)"),
            vec![
                "Argument out of range for 'scaleX' in noise() (got -0.001, clamped to 1)"
                    .to_string()
            ]
        );
        // Every accepted spelling parses and compiles without a diagnostic.
        for literal in ["5.0", "1.0"].iter() {
            let body = format!("noise(scaleX: {literal}).write(o0)");
            let plan = compile_dsl(&program(&body), "numbers.dsl").expect("literal compiles");
            assert!(
                plan.diagnostics.is_empty(),
                "{literal}: {:?}",
                plan.diagnostics
            );
        }
        // A unary sign is its own operator token, so `+0.001` is a plus token
        // followed by the number 0.001.
        let tokens = tokenize_dsl("+0.001", "numbers.dsl").expect("signed literal lexes");
        assert_eq!(tokens[0].lexeme, "+");
        assert_eq!(tokens[0].number_value, None);
        assert_eq!(tokens[1].number_value, Some(0.001));
        // An exponent letter splits the mantissa off: `1e-3` is NUMBER 1,
        // IDENT `e`, Operator `-`, NUMBER 3, whatever the letter's case.
        for (literal, ident) in [("1e-3", "e"), ("1E-3", "E")].iter() {
            let tokens = tokenize_dsl(literal, "numbers.dsl").expect("literal lexes");
            let lexemes: Vec<&str> = tokens.iter().map(|token| token.lexeme.as_str()).collect();
            assert_eq!(lexemes, vec!["1", *ident, "-", "3", ""], "{literal}");
            assert_eq!(tokens[0].number_value, Some(1.0), "{literal}");
            assert_eq!(tokens[1].number_value, None, "{literal}");
        }
        // `1.0e5` keeps the whole fraction and splits only the letter.
        let tokens = tokenize_dsl("1.0e5", "numbers.dsl").expect("literal lexes");
        assert_eq!(tokens[0].number_value, Some(1.0));
        assert_eq!(tokens[1].lexeme, "e5");
    }

    #[test]
    fn number_literals_2x_out_of_range_mantissas_are_located_errors() {
        // A mantissa too large for f64 must be a located error, not infinity.
        let digits = "1".repeat(400);
        let body = format!("noise(scaleX: {digits}).write(o0)");
        let error = tokenize_dsl(&body, "numbers.dsl").unwrap_err();
        assert_eq!(
            (error.line, error.column, error.message.as_str()),
            (1, 15, "Number out of range"),
            "{digits}"
        );
        // The previous behaviour let these through as `inf`.
        assert!(
            parse_dsl(&program(&body), "numbers.dsl").is_err(),
            "{digits}"
        );
    }

    #[test]
    fn number_literals_2x_exponent_letters_are_not_number_errors() {
        // With no exponent grammar there is no dangling exponent to reject: the
        // number ends at its mantissa and the parser reports the stray
        // identifier instead of a number error.
        for (literal, ident) in [("1e", "e"), ("1e+", "e"), ("1e-", "e"), ("1E", "E")] {
            let body = format!("noise(scaleX: {literal}).write(o0)");
            let tokens = tokenize_dsl(&body, "numbers.dsl").expect("no exponent error");
            let lexemes: Vec<&str> = tokens.iter().map(|token| token.lexeme.as_str()).collect();
            assert_eq!(lexemes[4], "1", "{literal}");
            assert_eq!(lexemes[5], ident, "{literal}");
            let error = parse_dsl(&program(&body), "numbers.dsl").unwrap_err();
            assert_eq!(
                (error.line, error.column, error.message.as_str()),
                (3, 16, "Expected \")\""),
                "{literal}"
            );
        }
    }

    #[test]
    fn number_literals_2x_second_fraction_never_becomes_a_silent_value() {
        // `1.2.3` lexes as the numbers 1.2 and .3; the second fraction is a
        // stray token, so the parser fails at its line and column instead of
        // truncating the literal or producing NaN.
        let body = "noise(scaleX: 1.2.3).write(o0)";
        let numbers: Vec<String> = tokenize_dsl(body, "numbers.dsl")
            .expect("split lexing")
            .into_iter()
            .filter(|token| token.kind == super::super::TokenKind::Number)
            .map(|token| token.lexeme)
            .collect();
        assert_eq!(numbers, vec!["1.2".to_string(), ".3".to_string()]);
        let error = parse_dsl(&program(body), "numbers.dsl").unwrap_err();
        assert_eq!((error.line, error.column), (3, 18), "{error}");
        assert!(error.message.contains("Expected"), "{error}");
        for literal in ["1.0.0", "1..2", "0.5.foo"].iter() {
            let body = format!("noise(scaleX: {literal}).write(o0)");
            assert!(
                parse_dsl(&program(&body), "numbers.dsl").is_err(),
                "{literal}"
            );
        }
    }
}

#[cfg(test)]
mod utf8_bom_2x_tests {
    use super::super::{DslBinding, DslChain, DslProgram, compile_dsl, unparse_dsl};
    use super::parse_dsl;

    const PROGRAM: &str =
        "search synth\nlet saved = noise(seed: 64)\nnoise(seed: 5).write(o0)\nrender(o0)\n";

    // Every statement's 1-based line and column, in source order. Byte offsets
    // are not compared: a BOM necessarily shifts them by its own three bytes.
    fn places(program: &DslProgram) -> Vec<(usize, usize)> {
        let mut places: Vec<(usize, usize)> = vec![(program.loc.line, program.loc.column)];
        places.extend(
            program
                .bindings
                .iter()
                .map(|binding: &DslBinding| (binding.loc.line, binding.loc.column)),
        );
        places.extend(
            program
                .chains
                .iter()
                .map(|chain: &DslChain| (chain.loc.line, chain.loc.column)),
        );
        if let Some(render) = &program.render {
            places.push((render.loc.line, render.loc.column));
        }
        places
    }

    #[test]
    fn utf8_bom_2x_parses_search_let_and_chain_at_line_one() {
        let bare = parse_dsl(PROGRAM, "bom.dsl").expect("the plain source parses");
        assert_eq!(
            places(&bare),
            vec![(1, 1), (2, 1), (3, 1), (4, 1)],
            "search, let, chain and render each open a statement"
        );
        let bommed = parse_dsl(&format!("\u{feff}{PROGRAM}"), "bom.dsl")
            .expect("a leading BOM does not change the program");
        assert_eq!(places(&bommed), places(&bare));
        assert_eq!(unparse_dsl(&bommed), unparse_dsl(&bare));
        let indented = parse_dsl(&format!("\u{feff}   {PROGRAM}"), "bom.dsl")
            .expect("a BOM then indentation does not change the program");
        // The program location is its first token, so it follows indentation;
        // every statement keeps its own line and column.
        assert_eq!((indented.loc.line, indented.loc.column), (1, 4));
        assert_eq!(places(&indented)[1..], places(&bare)[1..]);
        assert_eq!(unparse_dsl(&indented), unparse_dsl(&bare));
    }

    #[test]
    fn utf8_bom_2x_keeps_parse_and_compile_diagnostics_in_place() {
        let invalid = "search synth\nnotReal 3\n";
        let bare = parse_dsl(invalid, "bom.dsl").unwrap_err();
        let bommed = parse_dsl(&format!("\u{feff}{invalid}"), "bom.dsl").unwrap_err();
        assert_eq!((bare.line, bare.column), (2, 9), "{bare}");
        assert_eq!(
            (bare.line, bare.column, &bare.message),
            (bommed.line, bommed.column, &bommed.message)
        );
        assert_eq!(bommed.index, bare.index + '\u{feff}'.len_utf8());
        let unroutable = "search synth\nnoise().write(5)\n";
        let bare_error = compile_dsl(unroutable, "bom.dsl").unwrap_err();
        let bom_error = compile_dsl(&format!("\u{feff}{unroutable}"), "bom.dsl").unwrap_err();
        assert_eq!(bare_error.line, 2, "{bare_error}");
        assert_eq!(
            (bare_error.line, bare_error.column, &bare_error.message),
            (bom_error.line, bom_error.column, &bom_error.message)
        );
        let plan = compile_dsl(
            "\u{feff}search synth\nsolid(color: #ff0000).write(o0)\nrender(o0)\n",
            "bom.dsl",
        )
        .expect("a leading BOM still compiles");
        assert!(plan.diagnostics.is_empty(), "{:?}", plan.diagnostics);
    }
}

#[cfg(test)]
mod utf8_bom_contract_2x_tests {
    use super::super::{DslValue, RenderStep, compile_dsl, unparse_dsl};
    use super::{DslChainElement, parse_dsl};

    // A leading BOM before `search`, a comment, a directive or whitespace must
    // leave parse output, unparsed text and compile diagnostics unchanged. Byte
    // offsets are excluded on purpose: a BOM shifts them by its own three bytes,
    // while the reported 1-based lines and columns must not move.
    const SOURCES: [&str; 6] = [
        "search synth\nseed 3\nnoise().write(o0)\nrender(o0)\n",
        "/* lead */ search synth\nnoise().write(o0)\nrender(o0)\n",
        "// lead\nsearch synth\nnoise().write(o0)\nrender(o0)\n",
        "search synth\nshaders 1\nnoise().write(o0)\nrender(o0)\n",
        "search synth\nseed 7\ngamut p3\nmigration 2\nnoise().write(o0)\nrender(o0)\n",
        "\r\nsearch synth\nnoise().write(o0)\nrender(o0)\n",
    ];

    #[test]
    fn utf8_bom_2x_leading_bom_matches_bom_free_compilation() {
        for source in SOURCES {
            let bare = parse_dsl(source, "bom.dsl").expect("the plain source parses");
            let bommed = parse_dsl(&format!("\u{feff}{source}"), "bom.dsl")
                .expect("a leading BOM does not change the program");
            let places = |program: &super::DslProgram| {
                let mut places: Vec<(usize, usize)> = vec![(program.loc.line, program.loc.column)];
                places.extend(
                    program
                        .bindings
                        .iter()
                        .map(|binding| (binding.loc.line, binding.loc.column)),
                );
                places.extend(
                    program
                        .chains
                        .iter()
                        .map(|chain| (chain.loc.line, chain.loc.column)),
                );
                places.push((
                    program.render.as_ref().map_or(0, |render| render.loc.line),
                    program
                        .render
                        .as_ref()
                        .map_or(0, |render| render.loc.column),
                ));
                places
            };
            assert_eq!(places(&bommed), places(&bare), "source {source:?}");
            assert_eq!(
                unparse_dsl(&bommed),
                unparse_dsl(&bare),
                "source {source:?}"
            );
            let bare_plan = compile_dsl(source, "bom.dsl").expect("the plain source compiles");
            let bom_plan = compile_dsl(&format!("\u{feff}{source}"), "bom.dsl")
                .expect("a leading BOM does not change compilation");
            assert_eq!(
                bom_plan.diagnostics, bare_plan.diagnostics,
                "source {source:?}"
            );
            assert_eq!(bom_plan.search, bare_plan.search, "source {source:?}");
            assert_eq!(bom_plan.ast.gamut, bare_plan.ast.gamut, "source {source:?}");
            assert_eq!(bom_plan.render_surface, bare_plan.render_surface);
            // Step kinds and locations agree; the map keys are a plain debug
            // rendering so a mismatch names the step instead of a byte offset.
            assert_eq!(shape(&bom_plan), shape(&bare_plan), "source {source:?}");
        }
    }

    fn shape(plan: &super::super::RenderPlan) -> Vec<(String, usize, usize)> {
        plan.chains
            .iter()
            .flat_map(|chain| chain.steps.iter())
            .map(|step| {
                let (kind, loc) = match step {
                    RenderStep::Read { loc, .. } => ("read", loc),
                    RenderStep::Effect { loc, .. } => ("effect", loc),
                    RenderStep::Write { loc, .. } => ("write", loc),
                    RenderStep::Read3d { loc, .. } => ("read3d", loc),
                    RenderStep::Write3d { loc, .. } => ("write3d", loc),
                };
                (kind.to_owned(), loc.line, loc.column)
            })
            .collect()
    }

    #[test]
    fn utf8_bom_2x_string_bom_survives_into_parsed_value_and_compiled_param() {
        // `filter/text` takes a string `text` parameter, so a BOM inside that
        // literal must reach the compiled step as data. Raw and `\uFEFF`
        // spellings of the same character agree.
        let source = |literal: &str| {
            format!(
                "search synth, filter\nnoise().text(text: \"{literal}\").write(o0)\nrender(o0)\n"
            )
        };
        let raw = source("a\u{feff}b");
        let escaped = source("a\\uFEFFb");
        let text_of = |source: &str| {
            let program = parse_dsl(source, "bom.dsl").expect("the string source parses");
            let call = program
                .chains
                .iter()
                .flat_map(|chain| chain.calls.iter())
                .find_map(|element| match element {
                    DslChainElement::Call(call) if call.name == "text" => Some(call),
                    _ => None,
                })
                .expect("the text call parses");
            match &call.args[0].value {
                DslValue::String(value) => value.clone(),
                other => panic!("text is a string, got {other:?}"),
            }
        };
        assert_eq!(text_of(&raw), "a\u{feff}b");
        assert_eq!(text_of(&escaped), "a\u{feff}b");
        // The unparser writes the BOM back out, so a round trip keeps the byte.
        let program = parse_dsl(&raw, "bom.dsl").expect("the string source parses");
        let text = unparse_dsl(&program);
        assert!(text.contains('\u{feff}'), "unparsed text:\n{text}");
        let reparsed = parse_dsl(&text, "bom.dsl").expect("the unparsed text parses");
        assert_eq!(
            unparse_dsl(&reparsed),
            text,
            "unparsing a BOM literal is stable"
        );
        // Compilation carries it into the step's parameter unchanged.
        let plan = compile_dsl(&raw, "bom.dsl").expect("the string source compiles");
        assert!(plan.diagnostics.is_empty(), "{:?}", plan.diagnostics);
        let carried =
            plan.chains
                .iter()
                .flat_map(|chain| chain.steps.iter())
                .any(|step| match step {
                    RenderStep::Effect {
                        effect_id, params, ..
                    } => {
                        effect_id == "filter/text"
                            && params.get("text")
                                == Some(&crate::ParamValue::String("a\u{feff}b".to_owned()))
                    }
                    _ => false,
                });
        assert!(
            carried,
            "a compiled step keeps the BOM in `text`: {:?}",
            shape(&plan)
        );
    }

    #[test]
    fn utf8_bom_2x_stray_bom_fails_through_parse_and_compile_with_a_location() {
        // Not leading and not inside a string: `parse_dsl` and `compile_dsl`
        // report the lexer's single located error and neither panics.
        let source = "search synth\nnoise()\u{feff}.write(o0)\n";
        let parsed = parse_dsl(source, "bom.dsl").expect_err("a stray BOM is an error");
        assert_eq!((parsed.line, parsed.column), (2, 8), "{parsed}");
        assert_eq!(
            parsed.message, "L001: Unexpected character '\u{feff}' at line 2 col 8",
            "{parsed}"
        );
        let compiled = compile_dsl(source, "bom.dsl").expect_err("a stray BOM is an error");
        assert_eq!(
            (compiled.line, compiled.column, &compiled.message),
            (parsed.line, parsed.column, &parsed.message)
        );
        // A leading BOM is fine; a second one right after it is not.
        let double = parse_dsl("\u{feff}\u{feff}search synth\n", "bom.dsl")
            .expect_err("only one leading BOM is stripped");
        assert_eq!(
            (double.line, double.column, double.index),
            (1, 1, 3),
            "{double}"
        );
        // A BOM inside a literal on the same line is content, not an error.
        assert!(
            parse_dsl(
                "search synth\nnoise(tag: \"\u{feff}\").write(o0)\n",
                "bom.dsl"
            )
            .is_ok(),
            "a BOM inside a literal is data"
        );
    }
}

#[cfg(test)]
mod string_escapes_2x_tests {
    use super::super::unparse_dsl;
    use super::{DslChainElement, DslValue, parse_dsl};

    // The value of the first argument of the first call of the first chain.
    fn first_argument(source: &str) -> DslValue {
        let program = parse_dsl(source, "escapes.dsl").expect("the source parses");
        let DslChainElement::Call(call) = &program.chains[0].calls[0] else {
            panic!("the first chain element is a call");
        };
        call.args[0].value.clone()
    }

    #[test]
    fn string_escapes_2x_parse_reads_escaped_quote_and_backslash() {
        assert_eq!(
            first_argument("search synth\nnoise(tag: \"a\\\"b\").write(o0)\nrender(o0)\n"),
            DslValue::String("a\"b".into())
        );
        assert_eq!(
            first_argument("search synth\nnoise(tag: \"a\\\\b\").write(o0)\nrender(o0)\n"),
            DslValue::String("a\\b".into())
        );
        // `\\` is one backslash, so the next quote closes the literal.
        assert_eq!(
            first_argument("search synth\nnoise(tag: \"a\\\\\").write(o0)\nrender(o0)\n"),
            DslValue::String("a\\".into())
        );
    }

    #[test]
    fn string_escapes_2x_unparse_writes_escapes_that_parse_back() {
        let source =
            "search synth\nnoise(tag: \"a\\nb\", ids: [\"c\\\\d\"]).write(o0)\nrender(o0)\n";
        assert_eq!(first_argument(source), DslValue::String("a\nb".into()));

        let text = unparse_dsl(&parse_dsl(source, "escapes.dsl").expect("the source parses"));
        assert!(text.contains(r#""a\nb""#), "unparsed text:\n{text}");
        assert!(
            !text.contains("a\nb"),
            "a raw newline would end the literal:\n{text}"
        );
        assert!(text.contains(r#""c\\d""#), "unparsed text:\n{text}");

        // The escape the unparser writes must parse back to the same value, so
        // a reprint stays stable instead of failing on its second pass.
        let reparsed = parse_dsl(&text, "escapes.dsl").expect("the reprint parses");
        assert_eq!(unparse_dsl(&reparsed), text);
        let DslChainElement::Call(call) = &reparsed.chains[0].calls[0] else {
            panic!("the first chain element is a call");
        };
        assert_eq!(call.args[0].value, DslValue::String("a\nb".into()));
        let DslValue::Array { values, .. } = &call.args[1].value else {
            panic!("the second argument is an array");
        };
        assert_eq!(values, &vec![DslValue::String("c\\d".into())]);
    }

    #[test]
    fn string_escapes_2x_unterminated_at_eof_is_one_parse_diagnostic() {
        let error = parse_dsl("search synth\nseed 3\nnoise(tag: \"ab", "escapes.dsl").unwrap_err();
        assert_eq!(error.message, "L002: Unterminated string");
        assert_eq!(error.source_name, "escapes.dsl");
        // The diagnostic points at the opening quote on line 3.
        assert_eq!((error.line, error.column), (3, 12), "{error}");
    }

    #[test]
    fn string_escapes_2x_unicode_literal_parses_with_accurate_loc() {
        // The parsed value keeps every multi-byte character, and the argument's
        // location points at the opening quote by line, character column and
        // UTF-8 byte index.
        let program = parse_dsl(
            "search synth\nnoise(tag: \"αβ🚀\", ids: [\"é\"]).write(o0)\nrender(o0)\n",
            "escapes.dsl",
        )
        .expect("the source parses");
        let DslChainElement::Call(call) = &program.chains[0].calls[0] else {
            panic!("the first chain element is a call");
        };
        assert_eq!(call.args[0].value, DslValue::String("αβ🚀".into()));
        assert_eq!((call.args[0].loc.line, call.args[0].loc.column), (2, 12));
        assert_eq!(call.args[0].loc.index, 24);
        let DslValue::Array { values, .. } = &call.args[1].value else {
            panic!("the second argument is an array");
        };
        assert_eq!(values, &vec![DslValue::String("é".into())]);
        // The unparser writes the multi-byte text and it parses back unchanged.
        let text = unparse_dsl(&program);
        assert!(text.contains("αβ🚀"), "unparsed text:\n{text}");
        let reparsed = parse_dsl(&text, "escapes.dsl").expect("the reprint parses");
        let DslChainElement::Call(reprinted) = &reparsed.chains[0].calls[0] else {
            panic!("the first chain element is a call");
        };
        assert_eq!(reprinted.args[0].value, DslValue::String("αβ🚀".into()));
    }

    #[test]
    fn string_escapes_2x_unescaped_newline_is_one_parse_diagnostic() {
        let error = parse_dsl(
            "search synth\nnoise(tag: \"ab\ncd\").write(o0)\nrender(o0)\n",
            "escapes.dsl",
        )
        .unwrap_err();
        assert_eq!(error.message, "L002: Unterminated string");
        // The literal opens at the quote on line 2, not at the newline on 3.
        assert_eq!((error.line, error.column), (2, 12), "{error}");
    }
}

#[cfg(test)]
mod malformed_args_2x_tests {
    use super::super::{DslError, compile_dsl, parse_dsl};
    use super::DslChainElement;

    // A fixed three-line header means a reported line is always 2 and a column
    // always lands inside the malformed call on that line.
    fn source(body: &str) -> String {
        format!("search synth\n{body}.write(o0)\nrender(o0)\n")
    }

    fn err(body: &str) -> DslError {
        parse_dsl(&source(body), "args.dsl").expect_err(body)
    }

    #[test]
    fn malformed_args_2x_missing_value_after_colon_reports_one_error() {
        for (body, column) in [
            ("noise(scale:)", 13),
            ("noise(scale:, octaves: 2)", 13),
            ("noise(seed: 2, scale:)", 22),
        ] {
            let error = err(body);
            assert_eq!(error.message, "Expected DSL value", "{body}");
            assert_eq!((error.line, error.column), (2, column), "{body}");
            let compiled = compile_dsl(&source(body), "args.dsl").expect_err(body);
            assert_eq!(
                (compiled.message.as_str(), compiled.line, compiled.column),
                (error.message.as_str(), error.line, error.column),
                "{body}"
            );
        }
    }

    #[test]
    fn malformed_args_2x_empty_and_double_commas_name_the_empty_argument() {
        for (body, column) in [
            ("noise(,)", 7),
            ("noise(1,,2)", 9),
            ("noise(1, ,2)", 10),
            ("noise(seed: 1,,octaves: 2)", 15),
        ] {
            let error = err(body);
            assert_eq!(error.message, "Expected DSL value", "{body}");
            assert_eq!((error.line, error.column), (2, column), "{body}");
        }
    }

    #[test]
    fn malformed_args_2x_trailing_comma_closes_the_list() {
        // 2.x allows a trailing comma, so it ends the list instead of opening an
        // empty slot: the arguments are exactly the ones before it.
        for body in [
            "noise(1,)",
            "noise(seed: 2,)",
            "noise(seed: 2, )",
            "noise(scale: 1,)",
            "pick(1, 2,)",
        ] {
            let program = parse_dsl(&source(body), "args.dsl").expect(body);
            let DslChainElement::Call(call) = &program.chains[0].calls[0] else {
                panic!("the first chain element is a call: {body}");
            };
            let expected = if body.starts_with("pick") { 2 } else { 1 };
            assert_eq!(call.args.len(), expected, "{body}");
        }
        // The comma is still not a value: an empty or doubled slot is an error.
        for body in ["noise(scale: ,)", "noise(seed: 2,, octaves: 3)"] {
            assert_eq!(err(body).message, "Expected DSL value", "{body}");
        }
    }

    #[test]
    fn malformed_args_2x_subchain_trailing_comma_stays_tolerated() {
        // subchain() names are validated as warnings upstream, so its trailing
        // comma keeps compiling; the rule above stays local to ordinary calls.
        for source in [
            "search synth, filter\nnoise(seed: 1).subchain(name: \"a\",) { .invert() }.write(o0)\nrender(o0)\n",
            "search synth, filter\nnoise(seed: 1).subchain() { .invert() }.write(o0)\nrender(o0)\n",
        ] {
            assert!(parse_dsl(source, "subchain.dsl").is_ok(), "{source}");
            assert!(compile_dsl(source, "subchain.dsl").is_ok(), "{source}");
        }
    }

    #[test]
    fn malformed_args_2x_well_formed_argument_lists_still_parse() {
        for body in [
            "noise()",
            "noise(1)",
            "noise(1, 2, 3)",
            "noise(seed: 2, octaves: 3)",
            "noise(scale: pick(1, 2))",
            "noise(scale: [1, 2])",
        ] {
            assert!(parse_dsl(&source(body), "args.dsl").is_ok(), "{body}");
        }
    }
}

#[cfg(test)]
mod comment_in_arg_list_2x_tests {
    use super::super::{DslValue, compile_dsl, parse_dsl, unparse_dsl};
    use super::DslChainElement;

    // Same fixed three-line header as the malformed-argument tests, so the body
    // starts on line 2, column 1 and reported lines stay predictable.
    fn source(body: &str) -> String {
        format!("search synth, filter\n{body}.write(o0)\nrender(o0)\n")
    }

    fn first_call(body: &str) -> super::DslCall {
        let program = parse_dsl(&source(body), "comments.dsl").expect(body);
        let DslChainElement::Call(call) = &program.chains[0].calls[0] else {
            panic!("the first chain element is a call: {body}");
        };
        call.clone()
    }

    // (name, value, line, column) for each argument, in source order.
    fn args(body: &str) -> Vec<(Option<String>, String, usize, usize)> {
        first_call(body)
            .args
            .iter()
            .map(|argument| {
                let value = match &argument.value {
                    DslValue::Number(number) => format!("{number}"),
                    DslValue::String(text) => text.clone(),
                    other => format!("{other:?}"),
                };
                (
                    argument.name.clone(),
                    value,
                    argument.loc.line,
                    argument.loc.column,
                )
            })
            .collect()
    }

    #[test]
    fn comment_in_arg_list_2x_line_comment_between_named_arguments() {
        // The comment sits after the comma on line 2; the second argument is
        // still parsed, named, and located on line 3 where it is written.
        let call = first_call("noise(seed: 1, // c\n octaves: 2)");
        assert_eq!(call.arg_mode.as_deref(), Some("named"));
        assert_eq!(
            args("noise(seed: 1, // c\n octaves: 2)"),
            vec![
                (Some("seed".to_string()), "1".to_string(), 2, 13),
                (Some("octaves".to_string()), "2".to_string(), 3, 11),
            ]
        );
    }

    #[test]
    fn comment_in_arg_list_2x_line_comment_between_positional_arguments() {
        let call = first_call("noise(1, // c\n 2)");
        assert_eq!(call.arg_mode.as_deref(), Some("positional"));
        assert_eq!(
            args("noise(1, // c\n 2)"),
            vec![(None, "1".to_string(), 2, 7), (None, "2".to_string(), 3, 2),]
        );
        // Inside a nested call the same rule holds at a deeper column.
        assert_eq!(
            args("noise(scale: pick(1, // c\n 2))"),
            vec![(
                Some("scale".to_string()),
                {
                    let program =
                        parse_dsl(&source("noise(scale: pick(1, // c\n 2))"), "comments.dsl")
                            .expect("nested comment parses");
                    let DslChainElement::Call(call) = &program.chains[0].calls[0] else {
                        panic!("outer chain element is a call");
                    };
                    let DslValue::Call(inner) = &call.args[0].value else {
                        panic!("the scale argument is a call");
                    };
                    assert_eq!(inner.args.len(), 2);
                    assert_eq!(inner.name, "pick");
                    assert_eq!((inner.args[1].loc.line, inner.args[1].loc.column), (3, 2));
                    format!("{:?}", call.args[0].value)
                },
                2,
                14
            )],
        );
    }

    #[test]
    fn comment_in_arg_list_2x_line_comment_directly_before_closing_paren() {
        // The comment is the last token on the line, so the `)` opens line 3 and
        // the list still has exactly the one argument written before it.
        let call = first_call("noise(seed: 1 // c\n)");
        assert_eq!(call.arg_mode.as_deref(), Some("named"));
        assert_eq!(call.args.len(), 1);
        assert_eq!((call.args[0].loc.line, call.args[0].loc.column), (2, 13));
        // A comment-only body is an empty argument list, not an error.
        let empty = first_call("noise(// c\n)");
        assert!(empty.args.is_empty(), "{:?}", empty.args);
        assert_eq!(empty.arg_mode, None);
        let empty_block = first_call("noise(/* c */)");
        assert!(empty_block.args.is_empty(), "{:?}", empty_block.args);
    }

    #[test]
    fn comment_in_arg_list_2x_block_comment_between_arguments() {
        // A block comment before the value does not shift the argument name or
        // drop the value; the value starts where the comment ended.
        assert_eq!(
            args("noise(seed: /* c */ 1, octaves: 2)"),
            vec![
                (Some("seed".to_string()), "1".to_string(), 2, 21),
                (Some("octaves".to_string()), "2".to_string(), 2, 33),
            ]
        );
        // A block comment between the name and its colon keeps them separate.
        assert_eq!(
            args("noise(seed/*c*/: 1)"),
            vec![(Some("seed".to_string()), "1".to_string(), 2, 18)]
        );
        // The same in a nested list, where the comment ends right before `)`.
        assert_eq!(
            args("noise(scale: [1, /* c */ 2])"),
            vec![(
                Some("scale".to_string()),
                {
                    let program =
                        parse_dsl(&source("noise(scale: [1, /* c */ 2])"), "comments.dsl")
                            .expect("nested block comment parses");
                    let DslChainElement::Call(call) = &program.chains[0].calls[0] else {
                        panic!("outer chain element is a call");
                    };
                    let DslValue::Array { values, .. } = &call.args[0].value else {
                        panic!("the scale argument is an array");
                    };
                    assert_eq!(values.len(), 2);
                    format!("{:?}", call.args[0].value)
                },
                2,
                14
            )],
        );
    }

    #[test]
    fn comment_in_arg_list_2x_commented_call_compiles_and_unparses_cleanly() {
        // End to end: the commented source produces the same plan and the same
        // unparsed program as the comment-free source, with no diagnostics.
        let plain = "search synth\nnoise(seed: 1, octaves: 2).write(o0)\nrender(o0)\n";
        let commented = "search synth\nnoise(seed: 1, // c\n octaves: 2).write(o0)\nrender(o0)\n";
        let plan = compile_dsl(commented, "comments.dsl").expect("commented source compiles");
        assert!(plan.diagnostics.is_empty(), "{:?}", plan.diagnostics);
        assert_eq!(plan.chains[0].steps.len(), 2);
        let plain_program = parse_dsl(plain, "comments.dsl").expect("plain source parses");
        let commented_program =
            parse_dsl(commented, "comments.dsl").expect("commented source parses");
        assert_eq!(unparse_dsl(&commented_program), unparse_dsl(&plain_program));
    }

    #[test]
    fn comment_in_arg_list_2x_trailing_comment_at_eof_without_newline() {
        // No trailing newline: the last statement and its surface survive, the
        // render line is unchanged, and no error is raised.
        for source in [
            "search synth\nnoise().write(o0)\nrender(o0) // tail",
            "search synth\nnoise().write(o0)\nrender(o0)// tail",
            "search synth\nnoise().write(o0)\nrender(o0)/* tail */",
            "search synth\nnoise().write(o0)\nrender(o0)\n/* tail\n */",
        ] {
            let program = parse_dsl(source, "eof.dsl").expect(source);
            assert_eq!(
                program
                    .render
                    .as_ref()
                    .map(|surface| (surface.name.as_str(), surface.loc.line)),
                Some(("o0", 3)),
                "{source:?}"
            );
            let plan = compile_dsl(source, "eof.dsl").expect(source);
            assert_eq!(plan.render_surface, "o0", "{source:?}");
        }
        // The write argument is not swallowed by the trailing comment either.
        let program =
            parse_dsl("search synth\nnoise().write(o0)// tail", "eof.dsl").expect("parses");
        let DslChainElement::Call(call) = &program.chains[0].calls[1] else {
            panic!("the second chain element is the write call");
        };
        assert_eq!(call.name, "write");
        assert_eq!(call.args.len(), 1);
    }

    #[test]
    fn comment_in_arg_list_2x_unterminated_block_comment_at_eof_is_a_located_error() {
        // The lexer error reaches the parser unchanged, anchored on the opener.
        for (source, line, column) in [
            ("search synth\nnoise().write(o0)\nrender(o0)\n/* open", 4, 1),
            ("search synth\nnoise(scale: 1, /* open", 2, 17),
            ("search synth\nnoise(/*", 2, 7),
        ] {
            let error = parse_dsl(source, "eof.dsl").expect_err(source);
            assert_eq!(
                error.message, "L003: Unterminated block comment",
                "{source:?}"
            );
            assert_eq!((error.line, error.column), (line, column), "{source:?}");
            let compiled = compile_dsl(source, "eof.dsl").expect_err(source);
            assert_eq!(
                (compiled.message.as_str(), compiled.line, compiled.column),
                (error.message.as_str(), error.line, error.column),
                "{source:?}"
            );
        }
    }

    #[test]
    fn comment_in_arg_list_2x_slashes_inside_strings_are_string_text() {
        // A `//` or `/*` in a quoted literal is one string argument; the `)`
        // after it still closes the list and the literal keeps its text.
        assert_eq!(
            args("noise(name: \"a//b\")"),
            vec![(Some("name".to_string()), "a//b".to_string(), 2, 13)]
        );
        assert_eq!(
            args("noise(name: \"/*c*/\")"),
            vec![(Some("name".to_string()), "/*c*/".to_string(), 2, 13)]
        );
        // A real comment right after the literal is still a comment.
        assert_eq!(
            args("noise(name: \"a//b\" /* c */, seed: 1)"),
            vec![
                (Some("name".to_string()), "a//b".to_string(), 2, 13),
                (Some("seed".to_string()), "1".to_string(), 2, 35),
            ]
        );
    }
}

#[cfg(test)]
mod array_literals_2x_tests {
    use super::super::{DslError, DslValue, Location, unparse_dsl};
    use super::{DslChainElement, parse_dsl};

    // A fixed three-line header means a reported line is always 2.
    fn source(body: &str) -> String {
        format!("search synth, filter\n{body}.write(o0)\nrender(o0)\n")
    }

    fn program(body: &str) -> super::super::DslProgram {
        parse_dsl(&source(body), "arrays.dsl").expect(body)
    }

    fn first_call(body: &str) -> super::super::DslCall {
        let program = program(body);
        let DslChainElement::Call(call) = &program.chains[0].calls[0] else {
            panic!("the first chain element is a call");
        };
        call.clone()
    }

    // The value of the first argument of the first call of the first chain.
    fn first_argument(body: &str) -> DslValue {
        first_call(body).args[0].value.clone()
    }

    fn err(body: &str) -> DslError {
        parse_dsl(&source(body), "arrays.dsl").expect_err(body)
    }

    // The inner values of an array literal, ignoring its location.
    fn inner(value: &DslValue) -> Vec<DslValue> {
        let DslValue::Array { values, .. } = value else {
            panic!("an array literal, got {value:?}");
        };
        values.clone()
    }

    fn numbers(values: &[f64]) -> Vec<DslValue> {
        values.iter().copied().map(DslValue::Number).collect()
    }

    #[test]
    fn array_literals_2x_empty_array_parses_to_no_values() {
        let value = first_argument("noise(scale: [])");
        assert_eq!(
            inner(&value),
            Vec::new(),
            "an empty literal holds no values"
        );
        let DslValue::Array { loc, .. } = &value else {
            panic!("an array, got {value:?}");
        };
        let Location {
            line,
            column,
            index,
            ..
        } = loc;
        assert_eq!((*line, *column), (2, 14), "the '[' opens the literal");
        assert_eq!(*index, 34, "the byte offset of that '['");
        // The empty literal is data, not an absent argument.
        let call = first_call("noise(scale: [])");
        assert_eq!(call.args.len(), 1, "the empty array is one argument");
        assert_eq!(call.args[0].name.as_deref(), Some("scale"));
        // And it reprints as an empty literal, not as a dropped argument.
        assert!(
            unparse_dsl(&program("noise(scale: [])")).contains("scale: []"),
            "{}",
            unparse_dsl(&program("noise(scale: [])"))
        );
    }

    #[test]
    fn array_literals_2x_nested_arrays_keep_their_shape() {
        let values = inner(&first_argument("noise(scale: [[1, 2], [3, 4]])"));
        assert_eq!(values.len(), 2, "two inner literals");
        assert_eq!(
            inner(&values[0]),
            numbers(&[1.0, 2.0]),
            "first inner literal"
        );
        assert_eq!(
            inner(&values[1]),
            numbers(&[3.0, 4.0]),
            "second inner literal"
        );
        // Each inner literal carries its own location: the two '[[' brackets.
        let (DslValue::Array { loc: first, .. }, DslValue::Array { loc: second, .. }) =
            (&values[0], &values[1])
        else {
            panic!("both elements are arrays");
        };
        assert_eq!((first.column, second.column), (15, 23), "inner literals");
        // An empty literal nests too.
        let empties = inner(&first_argument("noise(scale: [[], []])"));
        assert_eq!(empties.len(), 2, "two inner literals");
        assert!(inner(&empties[0]).is_empty() && inner(&empties[1]).is_empty());
        // A mixed literal keeps its order.
        let mixed = inner(&first_argument("noise(scale: [1, [2, 3], 4])"));
        assert_eq!(mixed.len(), 3, "three elements");
        assert_eq!(mixed[0], DslValue::Number(1.0));
        assert_eq!(inner(&mixed[1]), numbers(&[2.0, 3.0]));
        assert_eq!(mixed[2], DslValue::Number(4.0));
    }

    #[test]
    fn array_literals_2x_nested_arrays_survive_a_reprint() {
        // The unparser writes the nesting back out, so a round trip keeps it.
        for (body, printed) in [
            ("noise(scale: [])", "scale: []"),
            (
                "noise(scale: [[1, 2], [3, 4]])",
                "scale: [[1.0, 2.0], [3.0, 4.0]]",
            ),
            ("noise(scale: [[], []])", "scale: [[], []]"),
            (
                "noise(scale: [1, [2, 3], 4])",
                "scale: [1.0, [2.0, 3.0], 4.0]",
            ),
        ] {
            let text = unparse_dsl(&program(body));
            assert!(text.contains(printed), "{body} reprints as:\n{text}");
            let reparsed = parse_dsl(&text, "arrays.dsl").expect(body);
            assert_eq!(unparse_dsl(&reparsed), text, "{body} is stable");
        }
    }

    #[test]
    fn array_literals_2x_trailing_comma_closes_the_literal() {
        // Upstream's literal grammar allows the closing comma, so it adds no
        // element, swallows nothing after it, and is dropped on reprint.
        for (body, expected) in [
            ("noise(scale: [1,])", numbers(&[1.0])),
            ("noise(scale: [1, 2,])", numbers(&[1.0, 2.0])),
            ("noise(scale: [1, 2, ])", numbers(&[1.0, 2.0])),
            ("noise(scale: [1,\n2,])", numbers(&[1.0, 2.0])),
        ] {
            assert_eq!(inner(&first_argument(body)), expected, "{body}");
            let text = unparse_dsl(&program(body));
            assert!(text.contains("scale: ["), "{body} reprints as:\n{text}");
        }
        // A nested literal's own comma and the outer one both close their list.
        let nested = inner(&first_argument("noise(scale: [[1, 2],])"));
        assert_eq!(nested.len(), 1, "one inner literal");
        assert_eq!(inner(&nested[0]), numbers(&[1.0, 2.0]));
        let both = inner(&first_argument("noise(scale: [[1,], [2,],])"));
        assert_eq!(both.len(), 2, "two inner literals");
        assert_eq!(inner(&both[0]), numbers(&[1.0]));
        assert_eq!(inner(&both[1]), numbers(&[2.0]));
        // The comma is not data, so the reprint is the plain array.
        let text = unparse_dsl(&program("noise(scale: [1, 2,])"));
        assert!(text.contains("scale: [1.0, 2.0]"), "{text}");
    }

    #[test]
    fn array_literals_2x_trailing_comma_in_arguments_closes_the_list() {
        // The argument-list rule holds when its last argument is an array,
        // empty or populated, named or positional: the trailing comma ends the
        // list and the array stays one argument.
        for body in [
            "noise(scale: [1, 2],)",
            "noise(scale: [],)",
            "noise([1, 2],)",
            "noise([],)",
        ] {
            assert_eq!(first_call(body).args.len(), 1, "{body}");
        }
        assert_eq!(
            inner(&first_argument("noise(scale: [1, 2],)")),
            numbers(&[1.0, 2.0])
        );
    }

    #[test]
    fn array_literals_2x_empty_slot_and_unclosed_literal_report_one_error() {
        // `[,]` is an empty slot, not an empty literal: the leading comma is
        // the missing value's place.
        let leading = err("noise(scale: [,])");
        assert_eq!(leading.message, "Expected DSL value", "{leading}");
        assert_eq!((leading.line, leading.column), (2, 15), "{leading}");
        // An unterminated literal reports the token that should have closed it.
        let unclosed = err("noise(scale: [1, 2)");
        assert_eq!(unclosed.message, "Expected \"]\"", "{unclosed}");
        assert_eq!((unclosed.line, unclosed.column), (2, 19), "{unclosed}");
    }

    #[test]
    fn array_literals_2x_well_formed_arrays_and_argument_lists_still_parse() {
        // No trailing comma: every form parses, and a reprint is stable.
        for body in [
            "noise(scale: [])",
            "noise(scale: [1])",
            "noise(scale: [1, 2])",
            "noise(scale: [[1, 2], [3, 4]])",
            "noise(scale: [], octaves: 3)",
            "noise(scale: [1, 2], octaves: 3)",
            "noise([1, 2])",
        ] {
            let text = unparse_dsl(&program(body));
            let reparsed = parse_dsl(&text, "arrays.dsl").expect(body);
            assert_eq!(unparse_dsl(&reparsed), text, "{body}");
        }
    }
}

#[cfg(test)]
mod number_literals_parse_2x_tests {
    use super::super::{DslChainElement, DslValue, compile_dsl, parse_dsl};

    fn program(body: &str) -> String {
        format!("search synth\nseed 3\n{body}\nrender(o0)\n")
    }

    // One call's name and its named/positional arguments.
    type Call = (String, Vec<(Option<String>, DslValue)>);

    // Every call of the first chain, in source order, with its arguments.
    fn calls(body: &str) -> Vec<Call> {
        let parsed = parse_dsl(&program(body), "numbers.dsl").expect("chain parses");
        parsed
            .chains
            .iter()
            .flat_map(|chain| chain.calls.iter())
            .filter_map(|element| match element {
                DslChainElement::Call(call) => Some((
                    call.name.clone(),
                    call.args
                        .iter()
                        .map(|arg| (arg.name.clone(), arg.value.clone()))
                        .collect(),
                )),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn number_literals_2x_fraction_arguments_reach_the_chain_in_order() {
        // The value arrives as the parsed f64 and the call after the chain dot
        // keeps its own place, so the literal never swallows a neighbour.
        let chain = calls("noise(scaleX: 2.5).out(o0)");
        assert_eq!(chain.len(), 2, "{chain:?}");
        assert_eq!(chain[0].0, "noise");
        assert_eq!(
            chain[0].1,
            vec![(Some("scaleX".to_string()), DslValue::Number(2.5))]
        );
        assert_eq!(chain[1].0, "out");
        assert!(
            matches!(chain[1].1.first(), Some((None, DslValue::Surface(_)))),
            "{chain:?}"
        );
        // A negative fraction is a unary minus over the number, and the minus
        // keeps the column where it was written.
        let chain = calls("noise(scaleX: -2.5).out(o0)");
        assert_eq!(
            chain[0].1,
            vec![(
                Some("scaleX".to_string()),
                DslValue::Unary {
                    operator: "-".to_string(),
                    argument: Box::new(DslValue::Number(2.5)),
                    loc: super::super::Location {
                        source_name: "numbers.dsl".to_string(),
                        line: 3,
                        column: 15,
                        index: 34,
                    },
                }
            )]
        );
        assert_eq!(chain[1].0, "out");
        // A leading-dot fraction is the same number, and an exponent letter is
        // not part of it: `1e5` is the number 1 then the identifier `e5`.
        assert_eq!(
            calls("noise(seed: .5).write(o0)")[0].1,
            vec![(Some("seed".to_string()), DslValue::Number(0.5))]
        );
        assert_eq!(
            calls("noise(seed: 00.5).write(o0)")[0].1,
            vec![(Some("seed".to_string()), DslValue::Number(0.5))]
        );
        assert_eq!(
            calls("noise(seed: 007).write(o0)")[0].1,
            vec![(Some("seed".to_string()), DslValue::Number(7.0))]
        );
        let error = parse_dsl(&program("noise(seed: 1e5).write(o0)"), "numbers.dsl")
            .expect_err("no exponent grammar");
        assert_eq!(
            (error.line, error.column, error.message.as_str()),
            (3, 14, "Expected \")\""),
            "{error}"
        );
    }

    #[test]
    fn number_literals_2x_glued_and_dotted_numbers_are_parser_diagnostics() {
        // The stray identifier or second fraction is not accepted as part of
        // the value: the parser stops at it with a located message.
        for (body, column) in [
            ("noise(seed: 12abc).write(o0)", 15),
            ("noise(seed: 1.2.3).write(o0)", 16),
            ("noise(seed: 0.5.foo).write(o0)", 16),
            ("noise(seed: 1..2).write(o0)", 14),
        ] {
            let error = parse_dsl(&program(body), "numbers.dsl").expect_err("must not parse");
            assert_eq!((error.line, error.column), (3, column), "{body}: {error}");
            assert_eq!(error.message, "Expected \")\"", "{body}: {error}");
        }
        // An exponent tail is NUMBER + IDENT, so the complaint is the stray
        // identifier on its own column, never a number error.
        for (body, column) in [
            ("noise(seed: 1e).write(o0)", 14),
            ("noise(seed: 1e+).write(o0)", 14),
            ("noise(seed: 1E-).write(o0)", 14),
            ("noise(seed: 1e5).write(o0)", 14),
        ] {
            let error = parse_dsl(&program(body), "numbers.dsl").expect_err("must not parse");
            assert_eq!(
                (error.line, error.column, error.message.as_str()),
                (3, column, "Expected \")\""),
                "{body}"
            );
            assert_eq!(error.source_name, "numbers.dsl", "{body}");
        }
    }

    #[test]
    fn number_literals_2x_accepted_spellings_compile_with_their_value() {
        // The compiler echoes the value it received, so the diagnostic text is
        // the observation that the literal arrived exactly as written.
        for (literal, got) in [("250.0", "250"), ("100000", "100000")] {
            let body = format!("noise(scaleX: {literal}).write(o0)");
            let plan = compile_dsl(&program(&body), "numbers.dsl").expect("literal compiles");
            let messages: Vec<String> = plan
                .diagnostics
                .into_iter()
                .map(|diagnostic| diagnostic.message)
                .collect();
            assert!(
                messages
                    .iter()
                    .any(|message| message.contains(&format!("got {got},"))),
                "{literal}: {messages:?}"
            );
        }
        // A value inside the accepted range compiles without a diagnostic, so
        // no clamp or parse failure happened on the way.
        for literal in ["50.0", "5.0", "100.0", "50"] {
            let body = format!("noise(scaleX: {literal}).write(o0)");
            let plan = compile_dsl(&program(&body), "numbers.dsl").expect("literal compiles");
            assert!(
                plan.diagnostics.is_empty(),
                "{literal}: {:?}",
                plan.diagnostics
            );
        }
        // Spellings below the accepted range still carry their exact value, so
        // the clamp reports the number the literal denoted.
        for (literal, got) in [("0.5", "0.5"), (".5", "0.5"), ("0.001", "0.001")] {
            let body = format!("noise(scaleX: {literal}).write(o0)");
            let plan = compile_dsl(&program(&body), "numbers.dsl").expect("literal compiles");
            let messages: Vec<String> = plan
                .diagnostics
                .into_iter()
                .map(|diagnostic| diagnostic.message)
                .collect();
            assert_eq!(
                messages,
                vec![format!(
                    "Argument out of range for 'scaleX' in noise() (got {got}, clamped to 1)"
                )],
                "{literal}"
            );
        }
    }
}

#[cfg(test)]
mod multiline_chain_2x_tests {
    use super::super::{RenderPlan, RenderStep, compile_dsl, parse_dsl, unparse_dsl};

    // A chain's compiled steps as names only, so two spellings of one chain
    // compare equal while their source locations (which do differ) are not
    // part of the observation.
    fn steps(plan: &RenderPlan) -> Vec<String> {
        plan.chains
            .iter()
            .flat_map(|chain| chain.steps.iter())
            .map(|step| match step {
                RenderStep::Read { surface, .. } => format!("read {surface}"),
                RenderStep::Effect {
                    effect_id,
                    explicit_params,
                    element_id,
                    ..
                } => format!("effect {effect_id} {explicit_params:?} {element_id:?}"),
                RenderStep::Write { surface, .. } => format!("write {surface}"),
                RenderStep::Read3d {
                    volume, geometry, ..
                } => {
                    format!("read3d {volume} {geometry}")
                }
                RenderStep::Write3d {
                    volume, geometry, ..
                } => {
                    format!("write3d {volume} {geometry}")
                }
            })
            .collect()
    }

    fn program(body: &str) -> String {
        format!("search synth, filter\nseed 3\n{body}\nrender(o0)\n")
    }

    fn compile(body: &str) -> RenderPlan {
        let source = program(body);
        let plan = compile_dsl(&source, "multiline.dsl").expect(&source);
        assert!(
            plan.diagnostics.is_empty(),
            "{body}: {:?}",
            plan.diagnostics
        );
        plan
    }

    #[test]
    fn multiline_chain_2x_break_before_dot_compiles_like_one_line() {
        let one_line = compile("noise().blur().write(o0)");
        assert_eq!(
            steps(&one_line),
            vec![
                "effect synth/noise [] None",
                "effect filter/blur [] None",
                "write o0"
            ]
        );
        for body in [
            "noise()\n  .blur()\n  .write(o0)",
            "noise()\n\n// a blank line and a comment\n  .blur()\n  .write(o0)",
            "let p = 1\nnoise()\n  .blur()\n  .write(o0)",
        ] {
            let plan = compile(body);
            assert_eq!(steps(&plan), steps(&one_line), "{body}");
            // One statement, not one per line: the whole program is the
            // single chain plus the `render` that closes it.
            assert_eq!(plan.chains.len(), 1, "{body}");
            assert_eq!(plan.ast.chains.len(), 1, "{body}");
        }
    }

    #[test]
    fn multiline_chain_2x_break_after_dot_compiles_like_one_line() {
        let one_line = compile("noise().blur().write(o0)");
        for body in [
            "noise().\n  blur().\n  write(o0)",
            "noise().blur().\nwrite(o0)",
            "noise().\n// comment after the dot\n  blur().\n  write(o0)",
        ] {
            let plan = compile(body);
            assert_eq!(steps(&plan), steps(&one_line), "{body}");
            assert_eq!(plan.chains.len(), 1, "{body}");
        }
    }

    #[test]
    fn multiline_chain_2x_multiline_arguments_compile_like_one_line() {
        let one_line_source = "noise(seed: 3, octaves: 2).blur().write(o0)";
        let one_line = compile(one_line_source);
        let one_line_reprint =
            unparse_dsl(&parse_dsl(&program(one_line_source), "multiline.dsl").unwrap());
        // A trailing comma ends the argument list on one line or many, so those
        // spellings compile to the same steps as the comma-free one.
        for trailing in [
            "noise(\n  seed: 3,\n  octaves: 2,\n)\n  .blur()\n  .write(o0)",
            "noise(\n  seed: 3,\n)\n  .blur()\n  .write(o0)",
            "noise(seed: 3, octaves: 2,).blur()\n  .write(o0)",
        ] {
            let plan = compile_dsl(&program(trailing), "multiline.dsl").expect(trailing);
            assert_eq!(plan.chains.len(), 1, "{trailing}");
        }
        assert_eq!(
            steps(&compile("noise(seed: 3, octaves: 2,).blur().write(o0)")),
            steps(&one_line),
            "a trailing comma keeps the arguments"
        );
        for body in [
            "noise(\n  seed: 3,\n  octaves: 2\n).blur().write(o0)",
            // Newlines around the separating comma and around the parens of
            // an argument list do not change the arguments.
            "noise(seed: 3\n, octaves: 2).blur().write(o0)",
            "noise(seed: 3,\noctaves: 2).blur().write(o0)",
            "noise(seed: 3, octaves: 2)\n  .blur()\n  .write(\n    o0\n  )",
            "noise(\n  seed: 3,\n  octaves: 2\n)\n  .blur(\n  )\n  .write(o0)",
        ] {
            let plan = compile(body);
            assert_eq!(steps(&plan), steps(&one_line), "{body}");
            assert_eq!(plan.chains.len(), 1, "{body}");
            // Reprinting folds every spelling onto the same one-line text.
            let reprinted = unparse_dsl(&parse_dsl(&program(body), "multiline.dsl").unwrap());
            assert_eq!(reprinted, one_line_reprint, "{body}");
        }
    }

    #[test]
    fn statements_2x_consecutive_top_level_lines_stay_distinct() {
        let plan = compile("noise().write(o0)\nnoise(seed: 4).write(o1)");
        assert_eq!(
            steps(&plan),
            vec![
                "effect synth/noise [] None",
                "write o0",
                "effect synth/noise [\"seed\"] None",
                "write o1"
            ]
        );
        assert_eq!(plan.chains.len(), 2);
        assert_eq!(plan.ast.chains.len(), 2);
        // Each statement keeps its own source line.
        let lines: Vec<usize> = plan.ast.chains.iter().map(|chain| chain.loc.line).collect();
        assert_eq!(lines, vec![3, 4]);

        // A leading dot on the next line continues the statement above it
        // instead of starting a new one.
        let continued = compile("noise()\n.write(o0)");
        assert_eq!(
            steps(&continued),
            vec!["effect synth/noise [] None", "write o0"]
        );
        assert_eq!(continued.chains.len(), 1);

        // `render` after a chain is its own final statement, not a chain call.
        let with_render = compile("noise().write(o0)");
        assert_eq!(
            steps(&with_render),
            vec!["effect synth/noise [] None", "write o0"]
        );
        assert_eq!(with_render.render_surface, "o0");
        assert_eq!(
            with_render
                .ast
                .render
                .as_ref()
                .map(|surface| surface.loc.line),
            Some(4)
        );
    }
}

// Upstream `lexer.js` (221-235) skips `/* ... */` between tokens, and the
// parser's `afterComments`/`collectComments` treat it as whitespace. A comment
// is therefore a boundary, never a splice: it separates its neighbours, it
// does not nest, and a stray `*/` is just the two operators.
#[cfg(test)]
mod inline_block_comments_2x_tests {
    use super::super::{DslValue, TokenKind, compile_dsl, tokenize_dsl, unparse_dsl};
    use super::{DslChainElement, parse_dsl};

    // Lexemes of the significant tokens, in source order.
    fn lexemes(source: &str) -> Vec<String> {
        tokenize_dsl(source, "comments.dsl")
            .expect("the source lexes")
            .into_iter()
            .filter(|token| token.kind != TokenKind::Eof)
            .map(|token| token.lexeme)
            .collect()
    }

    fn unparsed(source: &str) -> String {
        unparse_dsl(&parse_dsl(source, "comments.dsl").expect("the source parses"))
    }

    #[test]
    fn inline_block_comments_2x_separate_adjacent_tokens_without_merging() {
        assert_eq!(lexemes("search/*c*/synth"), vec!["search", "synth"]);
        assert_eq!(lexemes("let/*c*/a/*c*/=/*c*/1"), vec!["let", "a", "=", "1"]);
        assert_eq!(
            lexemes("noise(/*c*/scale/*c*/:/*c*/2/*c*/)"),
            vec!["noise", "(", "scale", ":", "2", ")"]
        );
        // Two numbers stay two tokens, so the second is a stray argument start
        // rather than the literal `12`.
        assert_eq!(lexemes("noise(1/*c*/2)"), vec!["noise", "(", "1", "2", ")"]);
        let error = parse_dsl("noise(1/*c*/2)", "comments.dsl").unwrap_err();
        assert_eq!((error.line, error.column), (1, 13), "{error}");
        // Between identifier characters the split is just as firm.
        assert_eq!(lexemes("se/**/arch synth"), vec!["se", "arch", "synth"]);
        assert!(parse_dsl("se/**/arch synth", "comments.dsl").is_err());
    }

    #[test]
    fn inline_block_comments_2x_match_whitespace_around_colon_and_dot() {
        assert_eq!(
            unparsed("noise(scale/*c*/: 2)"),
            unparsed("noise(scale: 2)")
        );
        assert_eq!(
            unparsed("noise()/*c*/./*c*/write(o0)"),
            unparsed("noise().write(o0)")
        );
        // A program with comments in every gap compiles like its spaced form.
        let commented = "search/*c*/synth\nlet/*c*/a/*c*/=/*c*/1\nnoise(/*c*/scaleX/*c*/:/*c*/2/*c*/)./*c*/write/*c*/(/*c*/o0/*c*/)\nrender/*c*/(o0)\n";
        let spaced = "search synth\nlet a = 1\nnoise(scaleX: 2).write(o0)\nrender(o0)\n";
        let plan = compile_dsl(commented, "comments.dsl").expect("commented program compiles");
        assert!(plan.diagnostics.is_empty(), "{:?}", plan.diagnostics);
        assert_eq!(unparsed(commented), unparsed(spaced));
        // A multi-line comment shifts the following token by its real lines.
        let program = parse_dsl("noise(\n/*multi\nline */\nscale: 2)", "comments.dsl")
            .expect("a multi-line comment parses");
        let DslChainElement::Call(call) = &program.chains[0].calls[0] else {
            panic!("the chain opens with a call");
        };
        assert_eq!(call.args[0].name.as_deref(), Some("scale"));
        assert_eq!((call.args[0].loc.line, call.args[0].loc.column), (4, 8));
        assert!(matches!(call.args[0].value, DslValue::Number(number) if number == 2.0));
    }

    #[test]
    fn inline_block_comments_2x_do_not_nest_and_a_stray_close_is_an_error() {
        // `/* a /* b */` closes at the first `*/`, so `noise()` is real code.
        assert_eq!(lexemes("/* a /* b */noise()"), vec!["noise", "(", ")"]);
        // The trailing `*/` is `*` then `/`, so the parse stops deterministically.
        assert_eq!(lexemes("*/"), vec!["*", "/"]);
        for (source, line, column) in [
            ("/* a /* b */ */", 1, 14),
            ("*/", 1, 1),
            ("noise() */ write(o0)", 1, 9),
        ] {
            let error = parse_dsl(source, "comments.dsl").unwrap_err();
            assert_eq!(
                (error.message.as_str(), error.line, error.column),
                ("Expected effect or IO function name", line, column),
                "{source:?}"
            );
        }
    }
}

/// Port of upstream `parseArguments`' named-argument rules: a call is
/// positional, named, or mixed, positional-after-named is refused at the
/// offending token, and named arguments are not checked against a parameter
/// list by the parser.
#[cfg(test)]
mod argument_list_diagnostics_2x_tests {
    use super::super::{DslChainElement, compile_dsl, parse_dsl};

    fn argument_locations(source: &str) -> Vec<(Option<String>, usize, usize)> {
        let parsed = parse_dsl(source, "args.dsl").expect("source parses");
        let call = parsed
            .chains
            .iter()
            .flat_map(|chain| chain.calls.iter())
            .find_map(|element| match element {
                DslChainElement::Call(call) if call.name == "noise" => Some(call),
                _ => None,
            })
            .expect("noise call is present");
        call.args
            .iter()
            .map(|arg| (arg.name.clone(), arg.loc.line, arg.loc.column))
            .collect()
    }

    #[test]
    fn argument_list_2x_columns_point_at_each_argument_in_order() {
        // Every argument records the location of its value, named or positional,
        // so a diagnostic under either form lands on the token it is about.
        assert_eq!(
            argument_locations("search synth\nnoise(scaleX: 2, scaleY: 4).write(o0)"),
            [
                (Some("scaleX".into()), 2, 15),
                (Some("scaleY".into()), 2, 26)
            ]
        );
        assert_eq!(
            argument_locations("search synth\nnoise(2, 4).write(o0)"),
            [(None, 2, 7), (None, 2, 10)]
        );
    }

    #[test]
    fn argument_list_2x_positional_after_named_fails_at_the_positional_token() {
        // `noise(scale: 2, 4)`: the error names the conflict and points at the
        // `4` that broke the named list, not at the call or the first argument.
        let mixed = parse_dsl(
            "search synth\nnoise(scale: 2, 4).write(o0)",
            "positional.dsl",
        )
        .unwrap_err();
        assert_eq!(mixed.message, "Cannot mix positional and named arguments");
        assert_eq!((mixed.line, mixed.column), (2, 17));
        assert_eq!(mixed.source_name, "positional.dsl");
        // A named argument in the first slot is the same error at the same
        // token, so the direction of the switch does not change the report.
        let leading =
            parse_dsl("search synth\nnoise(2, scaleX: 3).write(o0)", "leading.dsl").unwrap_err();
        assert_eq!(leading.message, "Cannot mix positional and named arguments");
        assert_eq!((leading.line, leading.column), (2, 10));
        // The parser rejects it, so nothing reaches the compiler.
        assert!(
            compile_dsl(
                "search synth\nnoise(scale: 2, 4).write(o0)",
                "positional.dsl"
            )
            .is_err()
        );
        // Two positional arguments stay accepted and keep their order.
        let positional = parse_dsl("search synth\nnoise(2, 4).write(o0)", "ok.dsl").unwrap();
        assert_eq!(
            argument_locations("search synth\nnoise(2, 4).write(o0)").len(),
            2,
            "{positional:?}"
        );
    }

    #[test]
    fn argument_list_2x_multiline_lists_keep_line_and_column_accuracy() {
        // The conflict is reported at the offending value's own line and column,
        // so an argument list wrapped across lines still points at the token that
        // broke the mode rather than at the call.
        let named_first = parse_dsl(
            "search synth\nnoise(\n  scaleX: 2,\n  4\n).write(o0)",
            "wrapped-named.dsl",
        )
        .unwrap_err();
        assert_eq!(
            named_first.message,
            "Cannot mix positional and named arguments"
        );
        assert_eq!((named_first.line, named_first.column), (4, 3));
        let positional_first = parse_dsl(
            "search synth\nnoise(\n  2,\n  scaleY: 4\n).write(o0)",
            "wrapped-pos.dsl",
        )
        .unwrap_err();
        assert_eq!(
            positional_first.message,
            "Cannot mix positional and named arguments"
        );
        assert_eq!((positional_first.line, positional_first.column), (4, 3));
        // A wrapped list that never switches mode stays accepted, and each
        // argument keeps the line it was written on.
        assert_eq!(
            argument_locations("search synth\nnoise(\n  scaleX: 2,\n  scaleY: 4\n).write(o0)"),
            [
                (Some("scaleX".into()), 3, 11),
                (Some("scaleY".into()), 4, 11)
            ]
        );
    }

    #[test]
    fn argument_list_2x_positional_then_keyword_stays_accepted_where_canonical_allows_it() {
        // `pick` takes ordered candidates plus a trailing `seed:` keyword, so
        // the seed may lead, sit between candidates, or follow them.
        for body in [
            "pick(1, seed: 4, 2)",
            "pick(seed: 4, 1, 2)",
            "pick(1, 2, seed: 4)",
        ] {
            let plan = compile_dsl(
                &format!("search synth\nnoise(scaleX:{body}).write(o0)"),
                "pick",
            )
            .expect("pick seed form is accepted");
            let crate::dsl::RenderStep::Effect { params, .. } = &plan.chains[0].steps[0] else {
                panic!("expected the noise generator")
            };
            assert_eq!(
                params["scaleX"],
                crate::param::ParamValue::Float(2.0),
                "{body}"
            );
        }
        // A random draw's `seed:` and a read's `_id:`/`_skip:` are metadata
        // keywords, so they may accompany positional arguments.
        for body in [
            "rand(0.5, seed: 4)",
            "randInt(1, 4, seed: 4)",
            "chance(0.5, seed: 4)",
        ] {
            assert!(
                parse_dsl(
                    &format!("search synth\nnoise(scaleX:{body}).write(o0)"),
                    "meta"
                )
                .is_ok(),
                "{body} carries a metadata keyword"
            );
        }
        // `use()` takes its target by position and its overrides by name, and
        // `read()` accepts `_id:` beside a positional surface.
        let uses = "search synth\npart p {noise(scaleX:2)}\nuse(p, _id: \"x\").write(o0)";
        assert!(compile_dsl(uses, "use.dsl").is_ok());
        let reads = "search synth\nread(o1, _id: \"x\").write(o0)";
        assert!(compile_dsl(reads, "read.dsl").is_ok());
        // A keyword the call does not treat as metadata is still a mix.
        assert!(
            parse_dsl(
                "search synth\nnoise(scaleX: 2, _id: \"x\").write(o0)",
                "effect-id"
            )
            .is_ok(),
            "_id: is a generic call keyword"
        );
        // Two positional draws are plain positional, not a mix.
        assert!(parse_dsl("search synth\nrand(0.5, 4).write(o0)", "rand").is_ok());
    }

    #[test]
    fn argument_list_2x_duplicate_named_argument_keeps_the_last_value() {
        // Upstream keeps the later value for a repeated key, so the parser
        // accepts the list and the call resolves once from the final value.
        let duplicated = "search synth\nnoise(scaleX: 2, scaleX: 3).write(o0)";
        let plan = compile_dsl(duplicated, "duplicate.dsl").expect("duplicate key compiles");
        let crate::dsl::RenderStep::Effect {
            params,
            explicit_params,
            ..
        } = &plan.chains[0].steps[0]
        else {
            panic!("expected the noise generator")
        };
        assert_eq!(params["scaleX"], crate::param::ParamValue::Float(3.0));
        assert_eq!(
            explicit_params,
            &["scaleX"],
            "one explicit parameter, not one per occurrence"
        );
        assert!(
            plan.diagnostics.is_empty(),
            "a repeated key is not a diagnostic: {:?}",
            plan.diagnostics
        );
        // The same rule holds through a `let` partial's invocation arguments.
        let rebound = compile_dsl(
            "search synth\nlet n=noise()\nn(scaleX: 2, scaleX: 5).write(o0)",
            "rebound.dsl",
        )
        .expect("duplicate key on a partial compiles");
        let crate::dsl::RenderStep::Effect { params, .. } = &rebound.chains[0].steps[0] else {
            panic!("expected the noise generator")
        };
        assert_eq!(params["scaleX"], crate::param::ParamValue::Float(5.0));
        // `_id:` keeps its own last-one-wins resolution instead of warning.
        let ids = "search synth\nnoise(scaleX:2, _id: \"a\", _id: \"b\").write(o0)";
        let identified = compile_dsl(ids, "ids.dsl").expect("repeated _id: compiles");
        assert!(
            identified.diagnostics.is_empty(),
            "{:?}",
            identified.diagnostics
        );
    }

    #[test]
    fn argument_list_2x_unknown_parameter_is_reported_against_the_call() {
        // The parser cannot know a parameter list, so an unknown name survives
        // parsing and the compiler reports it at the call with the accepted
        // names listed.
        let source = "search synth\nnoise(bogus: 2).write(o0)";
        let parsed = parse_dsl(source, "unknown.dsl").expect("unknown name still parses");
        assert_eq!(parsed.chains.len(), 1);
        let error = compile_dsl(source, "unknown.dsl").unwrap_err();
        assert_eq!(
            error.message,
            "Unknown parameter \"bogus\" for synth/noise; accepted: type, octaves, scaleX, \
             scaleY, seed, wrap, ridges, loopOffset, loopScale, speed, colorMode, hueRotation, \
             hueRange"
        );
        assert_eq!((error.line, error.column), (2, 1));
        // The accepted list is part of the message, so a name that is valid on
        // another effect is still unknown here.
        let alias = compile_dsl(
            "search synth\nnoise(noiseType:linear).write(o0)",
            "alias.dsl",
        )
        .unwrap_err();
        assert!(
            alias.message.starts_with("Unknown parameter \"noiseType\""),
            "{alias}"
        );
        // An unknown keyword beside a valid one does not change the report.
        let beside = compile_dsl(
            "search synth\nnoise(scaleX: 2, bogus: 3).write(o0)",
            "beside.dsl",
        )
        .unwrap_err();
        assert!(
            beside.message.starts_with("Unknown parameter \"bogus\""),
            "{beside}"
        );
        assert_eq!((beside.line, beside.column), (2, 1));
    }

    #[test]
    fn argument_list_2x_mixed_keyword_binding_keeps_declared_names() {
        // A valid named call binds each argument to the exact parameter name it
        // spelled, leaving the neighbouring defaults alone.
        let plan = compile_dsl(
            "search synth\nnoise(scaleX: 2, scaleY: 4).write(o0)",
            "named.dsl",
        )
        .expect("named call compiles");
        let crate::dsl::RenderStep::Effect {
            params,
            explicit_params,
            ..
        } = &plan.chains[0].steps[0]
        else {
            panic!("expected the noise generator")
        };
        use crate::param::ParamValue;
        assert_eq!(params["scaleX"], ParamValue::Float(2.0));
        assert_eq!(params["scaleY"], ParamValue::Float(4.0));
        assert_eq!(params["octaves"], ParamValue::Int(2), "untouched default");
        assert_eq!(explicit_params, &["scaleX", "scaleY"]);
        // A positional call binds by the effect's declared order instead.
        let ordered = compile_dsl("search synth\nnoise(20, 30).write(o0)", "ordered.dsl")
            .expect("positional call compiles");
        let crate::dsl::RenderStep::Effect {
            params,
            explicit_params,
            ..
        } = &ordered.chains[0].steps[0]
        else {
            panic!("expected the noise generator")
        };
        assert_eq!(params["type"], ParamValue::Int(20));
        // A second positional argument binds the next declared parameter,
        // octaves; the value 30 is clamped to that parameter's maximum of 8.
        assert_eq!(params["octaves"], ParamValue::Int(8));
        assert_eq!(explicit_params, &["type", "octaves"]);
        // A keyword must be spelled exactly; the enum value it carries is not
        // an identifier that could be mistaken for a name.
        assert_eq!(
            match parse_dsl("search synth\nnoise(type:linear).write(o0)", "type.dsl") {
                Ok(ast) => ast.chains.len(),
                Err(error) => panic!("{error}"),
            },
            1
        );
    }
}

// Effect-call argument lists: trailing commas, duplicate keywords, inline block
// comments and unclosed '(' diagnostics.
#[cfg(test)]
mod call_args_2x_tests {
    use super::super::{DslValue, Location, compile_dsl, error as dsl_error, parse_dsl};
    use super::{DslArgument, DslChainElement};

    // The header fixes a reported line at 2 and a column inside the call.
    fn source(body: &str) -> String {
        format!("search synth\n{body}.write(o0)\nrender(o0)\n")
    }

    fn first_call(body: &str) -> super::DslCall {
        let program = parse_dsl(&source(body), "call-args.dsl").expect(body);
        let DslChainElement::Call(call) = &program.chains[0].calls[0] else {
            panic!("the first chain element is a call: {body}");
        };
        call.clone()
    }

    // (name, value, location) for each argument, in source order.
    fn args(body: &str) -> Vec<(Option<String>, DslValue, Location)> {
        first_call(body)
            .args
            .iter()
            .map(|argument: &DslArgument| {
                (
                    argument.name.clone(),
                    argument.value.clone(),
                    argument.loc.clone(),
                )
            })
            .collect()
    }

    fn numbers(body: &str) -> Vec<String> {
        args(body)
            .into_iter()
            .map(|(_, value, _)| match value {
                DslValue::Number(number) => format!("{number}"),
                other => format!("{other:?}"),
            })
            .collect()
    }

    fn names(body: &str) -> Vec<Option<String>> {
        args(body).into_iter().map(|(name, _, _)| name).collect()
    }

    fn err(body: &str) -> dsl_error::DslError {
        parse_dsl(&source(body), "call-args.dsl").expect_err(body)
    }

    #[test]
    fn call_args_2x_trailing_comma_in_keyword_arguments_is_allowed() {
        // `noise(scaleX: 2, octaves: 3,)` keeps both keywords and nothing more.
        let both = args("noise(scaleX: 2, octaves: 3,)");
        assert_eq!(both.len(), 2, "{both:?}");
        assert_eq!(
            names("noise(scaleX: 2, octaves: 3,)"),
            [Some("scaleX".into()), Some("octaves".into())]
        );
        assert_eq!(numbers("noise(scaleX: 2, octaves: 3,)"), ["2", "3"]);
        assert_eq!(
            first_call("noise(scaleX: 2, octaves: 3,)")
                .arg_mode
                .as_deref(),
            Some("named")
        );
        // A single trailing comma after one keyword behaves the same, with or
        // without a space before the ')'.
        for body in ["noise(scaleX: 2,)", "noise(scaleX: 2, )"] {
            assert_eq!(numbers(body), ["2"], "{body}");
            assert_eq!(names(body), [Some("scaleX".into())], "{body}");
        }
        // The comma is not data: the reprint is the comma-free list.
        let reparsed = super::super::unparse_dsl(
            &parse_dsl(&source("noise(scaleX: 2, octaves: 3,)"), "call-args.dsl")
                .expect("the trailing comma parses"),
        );
        assert!(!reparsed.contains(", )"), "{reparsed}");
        assert!(!reparsed.contains(",)"), "{reparsed}");
    }

    #[test]
    fn call_args_2x_trailing_comma_in_positional_arguments_is_allowed() {
        assert_eq!(numbers("noise(2, 3,)"), ["2", "3"]);
        assert_eq!(names("noise(2, 3,)"), [None, None]);
        assert_eq!(
            first_call("noise(2, 3,)").arg_mode.as_deref(),
            Some("positional")
        );
        // Each argument keeps the location of its own value token, so the
        // trailing comma never shifts or invents a position.
        assert_eq!(
            args("noise(2, 3,)")
                .into_iter()
                .map(|(_, _, loc)| (loc.line, loc.column))
                .collect::<Vec<_>>(),
            [(2, 7), (2, 10)]
        );
        // The draw and array forms follow the same rule.
        for body in ["noise(scaleX: pick(1, 2),)", "noise(scaleX: [1, 2],)"] {
            assert_eq!(args(body).len(), 1, "{body}");
            assert_eq!(names(body), [Some("scaleX".into())], "{body}");
        }
        // A trailing comma still cannot stand in for a missing value.
        for body in ["noise(,)", "noise(2,,3)", "noise(2, ,3)"] {
            assert_eq!(err(body).message, "Expected DSL value", "{body}");
        }
    }

    #[test]
    fn call_args_2x_duplicate_keyword_arguments_keep_the_last_value() {
        // Last wins: the second `scaleX` overrides the first, and the call is
        // bound once to the surviving value.
        let plan = compile_dsl(&source("noise(scaleX: 2, scaleX: 5)"), "call-args.dsl")
            .expect("duplicate keyword compiles");
        let crate::dsl::RenderStep::Effect {
            params,
            explicit_params,
            ..
        } = &plan.chains[0].steps[0]
        else {
            panic!("expected the noise generator");
        };
        assert_eq!(params["scaleX"], crate::param::ParamValue::Float(5.0));
        assert_eq!(explicit_params, &["scaleX"], "{explicit_params:?}");
        // Both occurrences still reach the AST, in source order.
        assert_eq!(
            names("noise(scaleX: 2, scaleX: 5)"),
            [Some("scaleX".into()), Some("scaleX".into())]
        );
        assert_eq!(numbers("noise(scaleX: 2, scaleX: 5)"), ["2", "5"]);
        // Three occurrences resolve to the last, and a trailing comma does not
        // change that.
        let thrice = compile_dsl(
            &source("noise(seed: 1, seed: 2, seed: 9,)"),
            "call-args.dsl",
        )
        .expect("three keys with a trailing comma compile");
        let crate::dsl::RenderStep::Effect { params, .. } = &thrice.chains[0].steps[0] else {
            panic!("expected the noise generator");
        };
        assert_eq!(params["seed"], crate::param::ParamValue::Int(9));
    }

    #[test]
    fn call_args_2x_inline_block_comments_are_skipped_around_separators() {
        // `/* */` around ':', ',' and ')' leaves the same arguments as the
        // comment-free spelling, at the same value locations.
        for body in [
            "noise(scaleX /*a*/: 2, octaves: 3)",
            "noise(scaleX: /*b*/ 2, octaves: 3)",
            "noise(scaleX: 2 /*c*/, octaves: 3)",
            "noise(scaleX: 2, /*d*/ octaves: 3)",
            "noise(scaleX: 2, octaves: 3 /*e*/)",
            "noise(/*f*/ scaleX: 2, octaves: 3)",
            "noise(scaleX: 2, octaves: 3, /*g*/)",
        ] {
            assert_eq!(args(body).len(), 2, "{body}: {:?}", args(body));
            assert_eq!(numbers(body), ["2", "3"], "{body}");
            assert_eq!(
                names(body),
                [Some("scaleX".into()), Some("octaves".into())],
                "{body}"
            );
            // A comment occupies columns, so each value keeps the location of
            // its own token instead of the comment-free column.
            assert_eq!(
                args(body)
                    .into_iter()
                    .map(|(_, _, loc)| (loc.line, loc.column))
                    .collect::<Vec<_>>(),
                [
                    (2, body.find('2').expect("the first value") + 1),
                    (2, body.find('3').expect("the second value") + 1),
                ],
                "{body}"
            );
        }
        // Positional lists and a comment directly before the ')' too.
        for body in [
            "noise(2 /*a*/, 3)",
            "noise(2, /*b*/ 3)",
            "noise(2, 3 /*c*/)",
            "noise(2, 3, /*d*/)",
        ] {
            assert_eq!(numbers(body), ["2", "3"], "{body}");
        }
    }

    // A program that stops inside a call, so end of input is the next token.
    fn truncated(body: &str) -> dsl_error::DslError {
        parse_dsl(&format!("search synth\n{body}\n"), "call-args.dsl").expect_err(body)
    }

    #[test]
    fn call_args_2x_unclosed_paren_reports_missing_paren_at_the_next_token() {
        // A call still open at end of input names the ')' it wanted, blamed at
        // the start of the line after the last one. A trailing comma never
        // becomes a positional argument or moves the blame onto that comma.
        for body in [
            "noise(scaleX: 2",
            "noise(2",
            "noise(2, 3",
            "noise(scaleX: 2,",
            "noise(2,",
            "noise(scaleX: 2 /*c*/",
        ] {
            let error = truncated(body);
            assert_eq!(error.message, "Expected \")\"", "{body}: {error}");
            assert_eq!((error.line, error.column), (3, 1), "{body}: {error}");
        }
        // A token that is not ')' is blamed where it sits on the same line.
        let wrong = err("noise(scaleX: 2]");
        assert_eq!(wrong.message, "Expected \")\"", "{wrong}");
        assert_eq!((wrong.line, wrong.column), (2, 16), "{wrong}");
        // With more source on the line the blame lands on the token that broke
        // the list, here the '.' of the following call, not on the comment.
        let continued = err("noise(scaleX: 2,/*c*/ octaves: 3");
        assert_eq!(continued.message, "Expected \")\"", "{continued}");
        assert_eq!((continued.line, continued.column), (2, 33), "{continued}");
    }
}

// Canonical 2.x chain continuation: a call chain broken before its dot
// (`noise()\n  .blur()`), after its dot (`noise().\n  blur()`), or inside an
// argument list is one statement and compiles to exactly the steps of the
// single-line spelling. `//` and `/* */` comments between links and CRLF line
// endings are trivia, not statement boundaries.
#[cfg(test)]
mod multiline_chains_2x_tests {
    use super::super::{RenderPlan, RenderStep, compile_dsl, parse_dsl, unparse_dsl};

    // The reference spelling every continuation is compared against.
    const ONE_LINE: &str = "noise(seed: 3, octaves: 2).blur().write(o0)";

    fn program(body: &str) -> String {
        format!("search synth, filter\nseed 3\n{body}\nrender(o0)\n")
    }

    fn crlf_program(body: &str) -> String {
        format!("search synth, filter\r\nseed 3\r\n{body}\r\nrender(o0)\r\n")
    }

    // A chain's compiled steps as names only: source locations differ between
    // spellings, the plan they compile to does not.
    fn steps(plan: &RenderPlan) -> Vec<String> {
        plan.chains
            .iter()
            .flat_map(|chain| chain.steps.iter())
            .map(|step| match step {
                RenderStep::Read { surface, .. } => format!("read {surface}"),
                RenderStep::Effect {
                    effect_id,
                    explicit_params,
                    element_id,
                    ..
                } => format!("effect {effect_id} {explicit_params:?} {element_id:?}"),
                RenderStep::Write { surface, .. } => format!("write {surface}"),
                RenderStep::Read3d {
                    volume, geometry, ..
                } => format!("read3d {volume} {geometry}"),
                RenderStep::Write3d {
                    volume, geometry, ..
                } => format!("write3d {volume} {geometry}"),
            })
            .collect()
    }

    fn compile(source: &str) -> RenderPlan {
        let plan =
            compile_dsl(source, "chains.dsl").unwrap_or_else(|error| panic!("{source:?}: {error}"));
        assert!(
            plan.diagnostics.is_empty(),
            "{source:?}: {:?}",
            plan.diagnostics
        );
        plan
    }

    fn reprint(source: &str) -> String {
        unparse_dsl(&parse_dsl(source, "chains.dsl").expect("the source parses"))
    }

    fn references() -> (RenderPlan, String) {
        let source = program(ONE_LINE);
        let plan = compile(&source);
        let printed = reprint(&source);
        (plan, printed)
    }

    fn assert_single_chain(source: &str) {
        let (baseline, printed) = references();
        let plan = compile(source);
        assert_eq!(steps(&plan), steps(&baseline), "{source:?}");
        assert_eq!(plan.chains.len(), 1, "{source:?}: one chain plan");
        assert_eq!(plan.ast.chains.len(), 1, "{source:?}: one statement");
        assert_eq!(plan.render_surface, baseline.render_surface, "{source:?}");
        assert_eq!(reprint(source), printed, "{source:?}");
        let lines: Vec<usize> = plan.ast.chains.iter().map(|chain| chain.loc.line).collect();
        assert_eq!(
            lines,
            vec![3],
            "{source:?}: the chain starts at its statement"
        );
    }

    #[test]
    fn multiline_chains_2x_leading_dot_chain_parses_like_one_line() {
        for body in [
            "noise(seed: 3, octaves: 2)\n  .blur()\n  .write(o0)",
            // Indentation, tabs and blank lines between links are trivia.
            "noise(seed: 3, octaves: 2)\n\t.blur()\n\t\t.write(o0)",
            "noise(seed: 3, octaves: 2)\n\n  .blur()\n\n  .write(o0)",
            // A dot and the name it prefixes may sit on different lines.
            "noise(seed: 3, octaves: 2)\n  .\n  blur()\n  .\n  write(o0)",
            "noise(seed: 3, octaves: 2)\n  .blur().write(o0)",
        ] {
            assert_single_chain(&program(body));
        }
    }

    #[test]
    fn multiline_chains_2x_trailing_dot_chain_parses_like_one_line() {
        for body in [
            "noise(seed: 3, octaves: 2).\n  blur().\n  write(o0)",
            "noise(seed: 3, octaves: 2).\n\n  blur().\n  write(o0)",
            "noise(seed: 3, octaves: 2).\n\tblur().\n\twrite(o0)",
            "noise(seed: 3, octaves: 2).blur().\nwrite(o0)",
            "noise(seed: 3, octaves: 2).\nblur().\nwrite(o0)",
        ] {
            assert_single_chain(&program(body));
        }
    }

    #[test]
    fn multiline_chains_2x_mixed_dot_placement_parses_like_one_line() {
        for body in [
            "noise(seed: 3, octaves: 2).\n  blur()\n  .write(o0)",
            "noise(seed: 3, octaves: 2)\n  .blur().\n  write(o0)",
        ] {
            assert_single_chain(&program(body));
        }
    }

    #[test]
    fn multiline_chains_2x_comments_between_links_parse_like_one_line() {
        for body in [
            "noise(seed: 3, octaves: 2) // after the generator\n  .blur() // after blur\n  .write(o0)",
            "noise(seed: 3, octaves: 2).// after the dot\n  blur().// after the dot\n  write(o0)",
            "noise(seed: 3, octaves: 2)/* between */./* links */blur()/* more */.write(o0)",
            "noise(seed: 3, octaves: 2) /* a\nb */\n  .blur() /* a\nb */\n  .write(o0)",
            "noise(seed: 3, octaves: 2)\n// a comment line\n\n  .blur()\n/* c */\n  .write(o0)",
        ] {
            assert_single_chain(&program(body));
        }
    }

    #[test]
    fn multiline_chains_2x_multiline_argument_lists_parse_like_one_line() {
        for body in [
            "noise(\n  seed: 3,\n  octaves: 2\n)\n  .blur()\n  .write(o0)",
            "noise(seed: 3\n, octaves: 2)\n  .blur()\n  .write(o0)",
            "noise(seed: 3,\noctaves: 2).\n  blur().\n  write(\n    o0\n  )",
            "noise(seed: /* three */ 3, octaves: 2)\n  .blur(\n  )\n  .write(o0)",
            "noise(\n  seed: 3, // the seed\n  octaves: 2\n).\n  blur().\n  write(o0)",
        ] {
            assert_single_chain(&program(body));
        }
    }

    #[test]
    fn multiline_chains_2x_crlf_line_endings_parse_like_one_line() {
        let (baseline, printed) = references();
        for body in [
            "noise(seed: 3, octaves: 2)\r\n  .blur()\r\n  .write(o0)",
            "noise(seed: 3, octaves: 2).\r\n  blur().\r\n  write(o0)",
            "noise(seed: 3, octaves: 2)\r\n  .blur() // after blur\r\n  .write(o0)",
            "noise(seed: 3,\r\n octaves: 2)\r\n  .blur()\r\n  .write(o0)",
            "noise(seed: 3, octaves: 2)/* a\r\nb */\r\n  .blur()\r\n  .write(o0)",
        ] {
            let source = crlf_program(body);
            let plan = compile(&source);
            assert_eq!(steps(&plan), steps(&baseline), "{body:?}");
            assert_eq!(plan.chains.len(), 1, "{body:?}");
            assert_eq!(plan.ast.chains.len(), 1, "{body:?}");
            // CRLF is a line break, so the chain still starts on line 3 and
            // reprints onto the canonical one-line spelling.
            let lines: Vec<usize> = plan.ast.chains.iter().map(|chain| chain.loc.line).collect();
            assert_eq!(lines, vec![3], "{body:?}");
            assert_eq!(reprint(&source), printed, "{body:?}");
        }
    }

    #[test]
    fn multiline_chains_2x_continuation_does_not_join_statements() {
        // Two multiline chains stay two statements, each anchored at its own
        // first line: a leading dot continues the chain above it, it never
        // starts the next one.
        let source = program(
            "noise(seed: 3, octaves: 2)\n  .blur()\n  .write(o0)\nnoise(\n  seed: 3\n)\n  .write(o1)",
        );
        let plan = compile(&source);
        assert_eq!(
            steps(&plan),
            vec![
                "effect synth/noise [\"seed\", \"octaves\"] None",
                "effect filter/blur [] None",
                "write o0",
                "effect synth/noise [\"seed\"] None",
                "write o1",
            ]
        );
        assert_eq!(plan.chains.len(), 2);
        let lines: Vec<usize> = plan.ast.chains.iter().map(|chain| chain.loc.line).collect();
        assert_eq!(lines, vec![3, 6]);

        // A leading dot with no chain above it starts nothing.
        let error = parse_dsl(&program(".blur()"), "chains.dsl").expect_err(".blur()");
        assert_eq!(
            (error.message.as_str(), error.line, error.column),
            ("Expected effect or IO function name", 3, 1)
        );
        // A leading dot does not attach to a statement that is not a chain, so
        // it is still a statement start: the dot on line 4 is its first token.
        let error = parse_dsl(&program("let p = 1\n.blur()"), "chains.dsl").expect_err("let");
        assert_eq!(
            (error.message.as_str(), error.line, error.column),
            ("Expected effect or IO function name", 4, 1)
        );
        // A continued chain still has to close with a write; the checker
        // reports the chain at its first line, not at its last link.
        let error =
            compile_dsl(&program("noise(seed: 3)\n.blur()"), "chains.dsl").expect_err("no write");
        assert_eq!(
            (error.message.as_str(), error.line, error.column),
            ("S006: Generator chain must end with write(oN)", 3, 1)
        );
    }
}

#[cfg(test)]
mod expression_precedence_2x_tests {
    use super::super::{DslChainElement, DslValue, ScalarExpression, parse_dsl, tokenize_dsl};

    // A `let` value goes through the value grammar (`parse_value_expression`).
    fn program(expression: &str) -> String {
        format!("search synth\nlet x = {expression}\nnoise(scaleX: x).write(o0)\nrender(o0)\n")
    }

    // Arrow form: `() => expr` is the only value that reaches the scalar
    // expression grammar, so it is where the state expression rules show.
    fn arrow(expression: &str) -> String {
        format!("search synth\nnoise(scaleX: () => {expression}).write(o0)\nrender(o0)\n")
    }

    // The body of a bare call on line 2, for reading its arguments.
    fn call(argument: &str) -> String {
        format!("search synth\nnoise({argument}).write(o0)\nrender(o0)\n")
    }

    fn lexemes(source: &str) -> Vec<String> {
        tokenize_dsl(source, "precedence.dsl")
            .expect("source tokenizes")
            .iter()
            .filter(|token| token.kind != super::super::TokenKind::Eof)
            .map(|token| token.lexeme.clone())
            .collect()
    }

    fn arrow_shape(expression: &str) -> String {
        let args = first_call_args(&arrow(expression));
        match &args[0] {
            DslValue::Function(inner) => scalar_shape(inner),
            other => panic!("expected an arrow function value, got {other:?}"),
        }
    }

    fn scalar_shape(expression: &ScalarExpression) -> String {
        match expression {
            ScalarExpression::Bool(flag) => format!("{flag}"),
            ScalarExpression::Number(number) => format!("{number}"),
            ScalarExpression::State(name) => name.clone(),
            ScalarExpression::Unary(operator, argument) => {
                format!("({}{})", operator, scalar_shape(argument))
            }
            ScalarExpression::Binary(operator, left, right) => {
                format!(
                    "({} {operator} {})",
                    scalar_shape(left),
                    scalar_shape(right)
                )
            }
            ScalarExpression::Math(name, args) => format!("Math.{name}({})", args.len()),
        }
    }

    // The parser keeps no grouping node, so the tree shape is the observation:
    // a parenthesized operand appears as the nested node on that side, and a
    // group that wraps nothing but an atom collapses to that atom.
    fn shape(value: &DslValue) -> String {
        match value {
            DslValue::Number(number) => format!("{number}"),
            DslValue::Bool(flag) => format!("{flag}"),
            DslValue::Identifier { name, .. } => name.clone(),
            DslValue::Unary {
                operator, argument, ..
            } => format!("({}{})", operator, shape(argument)),
            DslValue::Binary {
                operator,
                left,
                right,
                ..
            } => format!("({} {operator} {})", shape(left), shape(right)),
            other => panic!("unexpected value shape: {other:?}"),
        }
    }

    fn bound(expression: &str) -> String {
        let parsed = parse_dsl(&program(expression), "precedence.dsl").expect("value parses");
        shape(&parsed.bindings[0].value)
    }

    // Value of the expression handed to `noise` positionally.
    fn argument(expression: &str) -> String {
        shape(&first_call_args(&call(expression))[0])
    }

    fn first_call_args(body: &str) -> Vec<DslValue> {
        let parsed = parse_dsl(body, "precedence.dsl").expect("calls parse");
        match &parsed.chains[0].calls[0] {
            DslChainElement::Call(call) => call.args.iter().map(|arg| arg.value.clone()).collect(),
            other => panic!("unexpected chain element: {other:?}"),
        }
    }

    // Every argument of a nested call, as its own shape, so an inner list that
    // was wrongly flattened into the outer one changes the result.
    fn nested_call_shapes(expression: &str) -> (String, Vec<String>) {
        let args = first_call_args(&call(expression));
        let DslValue::Call(inner) = &args[0] else {
            panic!("expected a nested call value, got {:?}", args[0]);
        };
        (
            inner.name.clone(),
            inner
                .args
                .iter()
                .map(|argument| shape(&argument.value))
                .collect(),
        )
    }

    #[test]
    fn expression_precedence_2x_multiplication_binds_tighter_than_addition() {
        assert_eq!(bound("1 + 2 * 3"), "(1 + (2 * 3))");
        assert_eq!(bound("1 * 2 + 3"), "((1 * 2) + 3)");
        assert_eq!(bound("1 + 2 / 3 - 4"), "((1 + (2 / 3)) - 4)");
        // Equal precedence stays left associative.
        assert_eq!(bound("1 - 2 - 3"), "((1 - 2) - 3)");
        assert_eq!(bound("8 / 4 * 2"), "((8 / 4) * 2)");
        assert_eq!(bound("2 * 3 * 4"), "((2 * 3) * 4)");
        // An identifier operand ranks like a number, on both sides.
        assert_eq!(bound("x + 1 * 2"), "(x + (1 * 2))");
        assert_eq!(bound("x * 2 + 1"), "((x * 2) + 1)");
        assert_eq!(bound("1 + 2 * 3 - 4 / 2"), "((1 + (2 * 3)) - (4 / 2))");
        assert_eq!(bound("-1 + 2 * -3"), "((-1) + (2 * (-3)))");
        // The same ladder holds for a call argument as for a `let` value.
        assert_eq!(argument("1 + 2 * 3"), "(1 + (2 * 3))");
        assert_eq!(argument("1 * 2 + 3"), "((1 * 2) + 3)");
    }

    #[test]
    fn expression_precedence_2x_chained_unary_operators_nest_inward() {
        assert_eq!(bound("--1"), "(-(-1))");
        assert_eq!(bound("-+1"), "(-(+1))");
        assert_eq!(bound("+-1"), "(+(-1))");
        assert_eq!(bound("---1"), "(-(-(-1)))");
        // A unary sign belongs to its operand, not to the surrounding product.
        assert_eq!(bound("-1 * 2"), "((-1) * 2)");
        assert_eq!(bound("2 * -1"), "(2 * (-1))");
        assert_eq!(bound("--1 + 2"), "((-(-1)) + 2)");
        // Chained unary on an identifier operand.
        assert_eq!(bound("-x"), "(-x)");
        assert_eq!(bound("--x"), "(-(-x))");
        assert_eq!(bound("-+x"), "(-(+x))");
        assert_eq!(bound("-(-x)"), "(-(-x))");
        assert_eq!(bound("--x * 3"), "((-(-x)) * 3)");
        assert_eq!(bound("-x * 3"), "((-x) * 3)");
        // The sign applies to the grouped operand, not to the first atom of it.
        assert_eq!(bound("-(1 + 2) * 3"), "((-(1 + 2)) * 3)");
    }

    #[test]
    fn expression_precedence_2x_parentheses_regroup_values_and_call_arguments() {
        assert_eq!(bound("(1 + 2) * 3"), "((1 + 2) * 3)");
        assert_eq!(bound("1 * (2 + 3)"), "(1 * (2 + 3))");
        // Redundant nesting collapses to the same tree.
        assert_eq!(bound("((1 + 2)) * 3"), "((1 + 2) * 3)");
        assert_eq!(bound("((1 + 2) * (3 - 4))"), "((1 + 2) * (3 - 4))");
        // An empty group and a group around a name reduce to the atom itself.
        assert_eq!(bound("((x))"), "x");
        assert_eq!(bound("(1) + 2"), "(1 + 2)");
        // The grouping holds the same way inside call arguments.
        let args = first_call_args(&call("scaleX: (1 + 2) * 3, seed: 2 * (3 + 4)"));
        assert_eq!(shape(&args[0]), "((1 + 2) * 3)");
        assert_eq!(shape(&args[1]), "(2 * (3 + 4))");
        // An argument keeps chained unaries inside its own parentheses.
        let args = first_call_args(&call("scaleX: -(-1), seed: --2"));
        assert_eq!(shape(&args[0]), "(-(-1))");
        assert_eq!(shape(&args[1]), "(-(-2))");
        // Nested groups in both operands of one product, and deeper nesting.
        let args = first_call_args(&call("scaleX: (1 + 2) * (3 - 4), seed: ((1 + 2) * 3) / -4"));
        assert_eq!(shape(&args[0]), "((1 + 2) * (3 - 4))");
        assert_eq!(shape(&args[1]), "(((1 + 2) * 3) / (-4))");
    }

    // A call nested as an argument keeps its own list: the inner group and the
    // inner unaries are not flattened, and the inner name is not the outer one.
    #[test]
    fn expression_precedence_2x_nested_call_arguments_keep_their_own_grouping() {
        let (name, shapes) = nested_call_shapes("scaleX: pick(1, (2 + 3) * 4, --5)");
        assert_eq!(name, "pick");
        assert_eq!(shapes, ["1", "((2 + 3) * 4)", "(-(-5))"]);
        // A group that only wraps one atom collapses without losing the atom.
        let (name, shapes) = nested_call_shapes("scaleX: pick(1, (2), 3)");
        assert_eq!(name, "pick");
        assert_eq!(shapes, ["1", "2", "3"]);
        let args = first_call_args(&call("scaleX: pick(1, (2), 3)"));
        let DslValue::Call(inner) = &args[0] else {
            panic!("expected a nested call, got {:?}", args[0]);
        };
        assert_eq!(inner.args.len(), 3);
    }

    #[test]
    fn expression_precedence_2x_arrow_scalar_expressions_follow_the_same_ranks() {
        // The `() => expr` value reaches the state-expression grammar, which
        // carries the same precedence ladder over state names like `time`.
        assert_eq!(arrow_shape("time + 1"), "(time + 1)");
        assert_eq!(arrow_shape("time * 2 + 1"), "((time * 2) + 1)");
        assert_eq!(arrow_shape("1 - 2 - 3"), "((1 - 2) - 3)");
        assert_eq!(arrow_shape("8 / 4 / 2"), "((8 / 4) / 2)");
        assert_eq!(arrow_shape("time < 2 * 3"), "(time < (2 * 3))");
        assert_eq!(arrow_shape("2 * 3 < time"), "((2 * 3) < time)");
        assert_eq!(arrow_shape("-time"), "(-time)");
        assert_eq!(arrow_shape("--time"), "(-(-time))");
        assert_eq!(arrow_shape("-+time"), "(-(+time))");
        assert_eq!(arrow_shape("-time * 2"), "((-time) * 2)");
        assert_eq!(arrow_shape("(time + 1) * 2"), "((time + 1) * 2)");
        assert_eq!(arrow_shape("2 * (time + 1)"), "(2 * (time + 1))");
        assert_eq!(arrow_shape("(time)"), "time");
        // `%` is with the product and `<` is the lowest rank there.
        assert_eq!(arrow_shape("time % 3 + 1"), "((time % 3) + 1)");
        assert_eq!(arrow_shape("1 + time % 3"), "(1 + (time % 3))");
        assert_eq!(arrow_shape("time + 1 < 4 * 2"), "((time + 1) < (4 * 2))");
        assert_eq!(arrow_shape("8 > time % 3"), "(8 > (time % 3))");
        // A group can carry a whole comparison under a unary sign.
        assert_eq!(arrow_shape("-(time < 2)"), "(-(time < 2))");
    }

    // `true`/`false` are atoms, and the 2.x lexer has no `!` and no `&&`, so
    // both are refused at the character rather than parsed as a logical node.
    #[test]
    fn expression_precedence_2x_boolean_values_are_atoms_and_bang_is_not_a_token() {
        assert_eq!(bound("true"), "true");
        assert_eq!(bound("false"), "false");
        assert_eq!(lexemes("true"), ["true"]);
        assert_eq!(lexemes("false"), ["false"]);
        // `&&` is two `&` characters, and `&` is not in the operator set
        // (`+-*/%<>`), so the first one is the located error.
        for (source, column) in [("!true", 9), ("true && false", 14)] {
            let error = parse_dsl(&program(source), "precedence.dsl")
                .expect_err("no logical operator in the value grammar");
            assert_eq!((error.line, error.column), (2, column), "{source}: {error}");
            assert!(
                error.message.contains("Unexpected character"),
                "{source}: {error}"
            );
        }
        // `!` is not a token at all, so tokenizing alone already refuses it.
        let error = tokenize_dsl("!true", "precedence.dsl").expect_err("no bang token");
        assert_eq!((error.line, error.column), (1, 1), "{error}");
        assert!(
            error.message.contains("Unexpected character") && error.message.contains('!'),
            "{error}"
        );
    }

    // `%` is one operator token like `+ - * / <`, so the lexer splits it out
    // even where a surrounding grammar would not use it. Its rank is asserted
    // only through the state grammar above, which is where it is admitted.
    #[test]
    fn expression_precedence_2x_percent_lexes_as_one_operator_token() {
        assert_eq!(lexemes("7 % 3"), ["7", "%", "3"]);
        assert_eq!(lexemes("time % 3 + 1"), ["time", "%", "3", "+", "1"]);
        assert_eq!(
            lexemes("1 + 2 * 3 - 4 / 5"),
            ["1", "+", "2", "*", "3", "-", "4", "/", "5"]
        );
    }
}
