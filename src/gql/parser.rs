//! A port of graphql-js 17's parser (`language/parser.ts`) for executable
//! documents. Every node keeps its source offset, so validation and execution
//! errors can point where graphql-js points.

use super::lexer::{Kind, Lexer, Token};
use super::GqlError;

#[derive(Debug, Clone, PartialEq)]
pub struct Name {
    pub value: String,
    pub pos: usize,
}

#[derive(Debug, Clone)]
pub struct Document {
    pub definitions: Vec<Definition>,
}

#[derive(Debug, Clone)]
pub enum Definition {
    Operation(OperationDefinition),
    Fragment(FragmentDefinition),
    /// A type-system definition or extension, kept only for
    /// `ExecutableDefinitions` to name.
    TypeSystem {
        keyword: String,
        name: Option<Name>,
        is_extension: bool,
        pos: usize,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OperationType {
    Query,
    Mutation,
    Subscription,
}

impl OperationType {
    pub fn as_str(self) -> &'static str {
        match self {
            OperationType::Query => "query",
            OperationType::Mutation => "mutation",
            OperationType::Subscription => "subscription",
        }
    }
}

#[derive(Debug, Clone)]
pub struct OperationDefinition {
    pub operation: OperationType,
    pub name: Option<Name>,
    pub variables: Vec<VariableDefinition>,
    pub directives: Vec<Directive>,
    pub selection_set: SelectionSet,
    pub pos: usize,
}

#[derive(Debug, Clone)]
pub struct VariableDefinition {
    /// The variable's name; `pos` is the `$`.
    pub variable: Name,
    pub ty: TypeNode,
    pub default: Option<ValueNode>,
    pub directives: Vec<Directive>,
    pub pos: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub enum TypeNode {
    Named(Name),
    List(Box<TypeNode>, usize),
    NonNull(Box<TypeNode>, usize),
}

impl TypeNode {
    pub fn pos(&self) -> usize {
        match self {
            TypeNode::Named(n) => n.pos,
            TypeNode::List(_, p) | TypeNode::NonNull(_, p) => *p,
        }
    }

    pub fn named(&self) -> &Name {
        match self {
            TypeNode::Named(n) => n,
            TypeNode::List(t, _) | TypeNode::NonNull(t, _) => t.named(),
        }
    }
}

impl std::fmt::Display for TypeNode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TypeNode::Named(n) => f.write_str(&n.value),
            TypeNode::List(t, _) => write!(f, "[{t}]"),
            TypeNode::NonNull(t, _) => write!(f, "{t}!"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct SelectionSet {
    pub selections: Vec<Selection>,
    pub pos: usize,
}

#[derive(Debug, Clone)]
pub enum Selection {
    Field(Field),
    FragmentSpread(FragmentSpread),
    InlineFragment(InlineFragment),
}

#[derive(Debug, Clone)]
pub struct Field {
    pub alias: Option<Name>,
    pub name: Name,
    pub arguments: Vec<Argument>,
    pub directives: Vec<Directive>,
    pub selection_set: Option<SelectionSet>,
    pub pos: usize,
}

impl Field {
    /// The response key: the alias, else the name.
    pub fn response_key(&self) -> &str {
        self.alias
            .as_ref()
            .map(|a| a.value.as_str())
            .unwrap_or(&self.name.value)
    }
}

#[derive(Debug, Clone)]
pub struct Argument {
    pub name: Name,
    pub value: ValueNode,
    pub pos: usize,
}

#[derive(Debug, Clone)]
pub struct FragmentSpread {
    pub name: Name,
    /// graphql-js `experimentalFragmentArguments`: `...F(a: 1)`.
    pub arguments: Vec<Argument>,
    pub directives: Vec<Directive>,
    pub pos: usize,
}

#[derive(Debug, Clone)]
pub struct InlineFragment {
    pub type_condition: Option<Name>,
    pub directives: Vec<Directive>,
    pub selection_set: SelectionSet,
    pub pos: usize,
}

#[derive(Debug, Clone)]
pub struct FragmentDefinition {
    pub name: Name,
    /// graphql-js `experimentalFragmentArguments`: `fragment F($a: Int)`.
    pub variables: Vec<VariableDefinition>,
    pub type_condition: Name,
    pub directives: Vec<Directive>,
    pub selection_set: SelectionSet,
    pub pos: usize,
}

#[derive(Debug, Clone)]
pub struct Directive {
    pub name: Name,
    pub arguments: Vec<Argument>,
    pub pos: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Variable(Name),
    Int(String),
    Float(String),
    String { value: String, block: bool },
    Boolean(bool),
    Null,
    Enum(String),
    List(Vec<ValueNode>),
    Object(Vec<ObjectField>),
}

#[derive(Debug, Clone, PartialEq)]
pub struct ValueNode {
    pub value: Value,
    pub pos: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ObjectField {
    pub name: Name,
    pub value: ValueNode,
    pub pos: usize,
}

pub struct Parser<'a> {
    lexer: Lexer<'a>,
    fragment_arguments: bool,
}

/// graphql-js `ParseOptions`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct ParseOptions {
    /// `experimentalFragmentArguments`: fragments declare variables and
    /// spreads pass them (`fragment F($a: Int) on T`, `...F(a: 1)`).
    pub fragment_arguments: bool,
}

type R<T> = Result<T, GqlError>;

/// graphql-js `parse()` for an executable document.
pub fn parse(source: &str) -> Result<Document, GqlError> {
    parse_with(source, ParseOptions::default())
}

/// graphql-js `parse(source, options)`.
pub fn parse_with(source: &str, options: ParseOptions) -> Result<Document, GqlError> {
    let mut p = Parser {
        lexer: Lexer::new(source),
        fragment_arguments: options.fragment_arguments,
    };
    p.lexer.advance()?;
    p.document()
}

/// graphql-js `parseConstValue`: one constant value literal (a default value).
pub fn parse_value(source: &str) -> Result<ValueNode, GqlError> {
    let mut p = Parser {
        lexer: Lexer::new(source),
        fragment_arguments: false,
    };
    p.lexer.advance()?;
    let v = p.value(true)?;
    p.expect(Kind::Eof)?;
    Ok(v)
}

impl<'a> Parser<'a> {
    fn token(&self) -> &Token {
        &self.lexer.token
    }

    fn peek(&self, kind: Kind) -> bool {
        self.lexer.token.kind == kind
    }

    fn src(&self) -> &'a str {
        self.lexer.source
    }

    fn unexpected(&self, token: Option<&Token>) -> GqlError {
        let t = token.unwrap_or(&self.lexer.token);
        GqlError::syntax(self.src(), t.start, format!("Unexpected {}.", t.desc()))
    }

    fn expect(&mut self, kind: Kind) -> R<Token> {
        let t = self.lexer.token.clone();
        if t.kind == kind {
            self.lexer.advance()?;
            Ok(t)
        } else {
            Err(GqlError::syntax(
                self.src(),
                t.start,
                format!("Expected {}, found {}.", kind.kind_desc(), t.desc()),
            ))
        }
    }

    fn expect_optional(&mut self, kind: Kind) -> R<bool> {
        if self.peek(kind) {
            self.lexer.advance()?;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    fn expect_keyword(&mut self, value: &str) -> R<()> {
        let t = self.lexer.token.clone();
        if t.kind == Kind::Name && t.value.as_deref() == Some(value) {
            self.lexer.advance()?;
            Ok(())
        } else {
            Err(GqlError::syntax(
                self.src(),
                t.start,
                format!("Expected \"{value}\", found {}.", t.desc()),
            ))
        }
    }

    fn name(&mut self) -> R<Name> {
        let t = self.expect(Kind::Name)?;
        Ok(Name {
            value: t.value.unwrap_or_default(),
            pos: t.start,
        })
    }

    /// `many`: open, one or more items, close.
    fn many<T>(
        &mut self,
        open: Kind,
        close: Kind,
        mut f: impl FnMut(&mut Self) -> R<T>,
    ) -> R<Vec<T>> {
        self.expect(open)?;
        let mut out = Vec::new();
        loop {
            out.push(f(self)?);
            if self.expect_optional(close)? {
                return Ok(out);
            }
        }
    }

    /// `optionalMany`: nothing, or open, one or more items, close.
    fn optional_many<T>(
        &mut self,
        open: Kind,
        close: Kind,
        mut f: impl FnMut(&mut Self) -> R<T>,
    ) -> R<Vec<T>> {
        if !self.expect_optional(open)? {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        loop {
            out.push(f(self)?);
            if self.expect_optional(close)? {
                return Ok(out);
            }
        }
    }

    /// `any`: open, zero or more items, close.
    fn any<T>(
        &mut self,
        open: Kind,
        close: Kind,
        mut f: impl FnMut(&mut Self) -> R<T>,
    ) -> R<Vec<T>> {
        self.expect(open)?;
        let mut out = Vec::new();
        while !self.expect_optional(close)? {
            out.push(f(self)?);
        }
        Ok(out)
    }

    fn document(&mut self) -> R<Document> {
        // many(SOF, parseDefinition, EOF)
        let mut definitions = Vec::new();
        loop {
            definitions.push(self.definition()?);
            if self.expect_optional(Kind::Eof)? {
                return Ok(Document { definitions });
            }
        }
    }

    fn definition(&mut self) -> R<Definition> {
        if self.peek(Kind::BraceL) {
            return Ok(Definition::Operation(self.operation()?));
        }
        let has_description = matches!(self.token().kind, Kind::String | Kind::BlockString);
        let keyword_token = if has_description {
            self.lexer.lookahead()?
        } else {
            self.token().clone()
        };
        if keyword_token.kind == Kind::BraceL && has_description {
            return Err(GqlError::syntax(
                self.src(),
                self.token().start,
                "Unexpected description, descriptions are not supported on shorthand queries."
                    .into(),
            ));
        }
        if keyword_token.kind == Kind::Name {
            let kw = keyword_token.value.clone().unwrap_or_default();
            match kw.as_str() {
                "schema" | "scalar" | "type" | "interface" | "union" | "enum" | "input"
                | "directive" => {
                    return self.type_system(false);
                }
                _ => {}
            }
            if has_description {
                return Err(GqlError::syntax(
                    self.src(),
                    self.token().start,
                    "Unexpected description, only GraphQL definitions support descriptions.".into(),
                ));
            }
            match kw.as_str() {
                "query" | "mutation" | "subscription" => {
                    return Ok(Definition::Operation(self.operation()?))
                }
                "fragment" => return Ok(Definition::Fragment(self.fragment_definition()?)),
                "extend" => return self.type_system(true),
                _ => {}
            }
        }
        Err(self.unexpected(Some(&keyword_token)))
    }

    /// Skip a type-system definition (recording its keyword and name).
    fn type_system(&mut self, is_extension: bool) -> R<Definition> {
        let pos = self.token().start;
        if matches!(self.token().kind, Kind::String | Kind::BlockString) {
            self.lexer.advance()?;
        }
        if is_extension {
            self.lexer.advance()?;
        }
        let keyword = self.token().value.clone().unwrap_or_default();
        self.lexer.advance()?;
        let name = if keyword != "schema" && self.peek(Kind::Name) {
            Some(Name {
                value: self.token().value.clone().unwrap_or_default(),
                pos: self.token().start,
            })
        } else {
            None
        };
        // skip to the end of this definition: balanced braces/parens
        let mut depth = 0i32;
        loop {
            match self.token().kind {
                Kind::Eof => break,
                Kind::BraceL | Kind::ParenL | Kind::BracketL => depth += 1,
                Kind::BraceR | Kind::ParenR | Kind::BracketR => {
                    depth -= 1;
                    if depth == 0 {
                        self.lexer.advance()?;
                        break;
                    }
                }
                Kind::Name if depth == 0 && self.lexer.last_end != pos => {
                    let v = self.token().value.as_deref().unwrap_or("");
                    if matches!(
                        v,
                        "query"
                            | "mutation"
                            | "subscription"
                            | "fragment"
                            | "schema"
                            | "scalar"
                            | "type"
                            | "interface"
                            | "union"
                            | "enum"
                            | "input"
                            | "directive"
                            | "extend"
                    ) && name.as_ref().is_none_or(|n| n.pos != self.token().start)
                    {
                        break;
                    }
                }
                _ => {}
            }
            self.lexer.advance()?;
        }
        Ok(Definition::TypeSystem {
            keyword,
            name,
            is_extension,
            pos,
        })
    }

    fn operation(&mut self) -> R<OperationDefinition> {
        let pos = self.token().start;
        if self.peek(Kind::BraceL) {
            return Ok(OperationDefinition {
                operation: OperationType::Query,
                name: None,
                variables: Vec::new(),
                directives: Vec::new(),
                selection_set: self.selection_set()?,
                pos,
            });
        }
        let op_token = self.expect(Kind::Name)?;
        let operation = match op_token.value.as_deref() {
            Some("query") => OperationType::Query,
            Some("mutation") => OperationType::Mutation,
            Some("subscription") => OperationType::Subscription,
            _ => return Err(self.unexpected(Some(&op_token))),
        };
        let name = if self.peek(Kind::Name) {
            Some(self.name()?)
        } else {
            None
        };
        let variables =
            self.optional_many(Kind::ParenL, Kind::ParenR, |p| p.variable_definition())?;
        let directives = self.directives(false)?;
        let selection_set = self.selection_set()?;
        Ok(OperationDefinition {
            operation,
            name,
            variables,
            directives,
            selection_set,
            pos,
        })
    }

    fn variable_definition(&mut self) -> R<VariableDefinition> {
        let pos = self.token().start;
        let variable = self.variable()?;
        self.expect(Kind::Colon)?;
        let ty = self.type_ref()?;
        let default = if self.expect_optional(Kind::Equals)? {
            Some(self.value(true)?)
        } else {
            None
        };
        let directives = self.directives(true)?;
        Ok(VariableDefinition {
            variable,
            ty,
            default,
            directives,
            pos,
        })
    }

    fn variable(&mut self) -> R<Name> {
        let start = self.token().start;
        self.expect(Kind::Dollar)?;
        let n = self.name()?;
        Ok(Name {
            value: n.value,
            pos: start,
        })
    }

    fn type_ref(&mut self) -> R<TypeNode> {
        let start = self.token().start;
        let ty = if self.expect_optional(Kind::BracketL)? {
            let inner = self.type_ref()?;
            self.expect(Kind::BracketR)?;
            TypeNode::List(Box::new(inner), start)
        } else {
            TypeNode::Named(self.name()?)
        };
        if self.expect_optional(Kind::Bang)? {
            return Ok(TypeNode::NonNull(Box::new(ty), start));
        }
        Ok(ty)
    }

    fn selection_set(&mut self) -> R<SelectionSet> {
        let pos = self.token().start;
        let selections = self.many(Kind::BraceL, Kind::BraceR, |p| p.selection())?;
        Ok(SelectionSet { selections, pos })
    }

    fn selection(&mut self) -> R<Selection> {
        if self.peek(Kind::Spread) {
            self.fragment()
        } else {
            Ok(Selection::Field(self.field()?))
        }
    }

    fn field(&mut self) -> R<Field> {
        let pos = self.token().start;
        let name_or_alias = self.name()?;
        let (alias, name) = if self.expect_optional(Kind::Colon)? {
            (Some(name_or_alias), self.name()?)
        } else {
            (None, name_or_alias)
        };
        let arguments = self.arguments(false)?;
        let directives = self.directives(false)?;
        let selection_set = if self.peek(Kind::BraceL) {
            Some(self.selection_set()?)
        } else {
            None
        };
        Ok(Field {
            alias,
            name,
            arguments,
            directives,
            selection_set,
            pos,
        })
    }

    fn arguments(&mut self, is_const: bool) -> R<Vec<Argument>> {
        self.optional_many(Kind::ParenL, Kind::ParenR, |p| {
            let pos = p.token().start;
            let name = p.name()?;
            p.expect(Kind::Colon)?;
            let value = p.value(is_const)?;
            Ok(Argument { name, value, pos })
        })
    }

    fn fragment(&mut self) -> R<Selection> {
        let pos = self.token().start;
        self.expect(Kind::Spread)?;
        let has_type_condition =
            self.token().kind == Kind::Name && self.token().value.as_deref() == Some("on");
        if !has_type_condition && self.peek(Kind::Name) {
            let name = self.name()?;
            let arguments = if self.fragment_arguments && self.peek(Kind::ParenL) {
                self.arguments(false)?
            } else {
                Vec::new()
            };
            let directives = self.directives(false)?;
            return Ok(Selection::FragmentSpread(FragmentSpread {
                name,
                arguments,
                directives,
                pos,
            }));
        }
        let type_condition = if has_type_condition {
            self.lexer.advance()?;
            Some(self.name()?)
        } else {
            None
        };
        let directives = self.directives(false)?;
        let selection_set = self.selection_set()?;
        Ok(Selection::InlineFragment(InlineFragment {
            type_condition,
            directives,
            selection_set,
            pos,
        }))
    }

    fn fragment_definition(&mut self) -> R<FragmentDefinition> {
        let pos = self.token().start;
        self.expect_keyword("fragment")?;
        if self.token().value.as_deref() == Some("on") {
            return Err(self.unexpected(None));
        }
        let name = self.name()?;
        let variables = if self.fragment_arguments {
            self.optional_many(Kind::ParenL, Kind::ParenR, |p| p.variable_definition())?
        } else {
            Vec::new()
        };
        self.expect_keyword("on")?;
        let type_condition = self.name()?;
        let directives = self.directives(false)?;
        let selection_set = self.selection_set()?;
        Ok(FragmentDefinition {
            name,
            variables,
            type_condition,
            directives,
            selection_set,
            pos,
        })
    }

    fn directives(&mut self, is_const: bool) -> R<Vec<Directive>> {
        let mut out = Vec::new();
        while self.peek(Kind::At) {
            let pos = self.token().start;
            self.lexer.advance()?;
            let name = self.name()?;
            let arguments = self.arguments(is_const)?;
            out.push(Directive {
                name,
                arguments,
                pos,
            });
        }
        Ok(out)
    }

    fn value(&mut self, is_const: bool) -> R<ValueNode> {
        let t = self.token().clone();
        let pos = t.start;
        let value = match t.kind {
            Kind::BracketL => {
                Value::List(self.any(Kind::BracketL, Kind::BracketR, |p| p.value(is_const))?)
            }
            Kind::BraceL => Value::Object(self.any(Kind::BraceL, Kind::BraceR, |p| {
                let fpos = p.token().start;
                let name = p.name()?;
                p.expect(Kind::Colon)?;
                let value = p.value(is_const)?;
                Ok(ObjectField {
                    name,
                    value,
                    pos: fpos,
                })
            })?),
            Kind::Int => {
                self.lexer.advance()?;
                Value::Int(t.value.unwrap_or_default())
            }
            Kind::Float => {
                self.lexer.advance()?;
                Value::Float(t.value.unwrap_or_default())
            }
            Kind::String | Kind::BlockString => {
                self.lexer.advance()?;
                Value::String {
                    value: t.value.unwrap_or_default(),
                    block: t.kind == Kind::BlockString,
                }
            }
            Kind::Name => {
                self.lexer.advance()?;
                match t.value.as_deref() {
                    Some("true") => Value::Boolean(true),
                    Some("false") => Value::Boolean(false),
                    Some("null") => Value::Null,
                    _ => Value::Enum(t.value.unwrap_or_default()),
                }
            }
            Kind::Dollar => {
                if is_const {
                    self.lexer.advance()?;
                    if self.peek(Kind::Name) {
                        let var = self.token().value.clone().unwrap_or_default();
                        return Err(GqlError::syntax(
                            self.src(),
                            t.start,
                            format!("Unexpected variable \"${var}\" in constant value."),
                        ));
                    }
                    return Err(self.unexpected(Some(&t)));
                }
                Value::Variable(self.variable()?)
            }
            _ => return Err(self.unexpected(None)),
        };
        Ok(ValueNode { value, pos })
    }
}
