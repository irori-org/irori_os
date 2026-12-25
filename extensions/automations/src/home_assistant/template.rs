//! A narrow part of Home Assistant's templates, said as an Irori expression (issue #149).
//!
//! Only a template that is one `{{ … }}` and nothing else, made of:
//!
//! - numbers, quoted text, `true`/`false`;
//! - `states('…') | float`, and `states('…')` or `is_state('…', …)` compared with a state;
//! - `now().hour`, `now().minute`;
//! - a variable set to a fixed value, or a script's field, also with `| default(…)`;
//! - `repeat.index` and `repeat.first`;
//! - `and`, `or`, `not`, comparisons, `+ - * /` and parentheses.
//!
//! Everything else is refused, with what it was. A default for an unavailable entity
//! (`float(0)`) is refused too: Irori counts an unavailable entity as not holding (rules.md K5),
//! and a default would make the flow act where Home Assistant's would, or the other way round.
//! So is `int`, which drops the fraction where `num()` keeps it, and `not` or `!=` on what an
//! entity reports: while it is unavailable, Home Assistant's would hold and Irori's would not.

use serde_json::Value;

use super::Build;
use irori_types::ValueShape;

/// The type of a part of an expression.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum Ty {
    Bool,
    Num,
    Text,
    /// `states('…')` before it is compared or made a number: Home Assistant's state as text.
    State,
}

#[derive(Debug, Clone)]
struct Typed {
    expr: String,
    ty: Ty,
    /// For `Ty::State`, the Home Assistant entity.
    ha: Option<String>,
}

impl Typed {
    fn of(expr: impl Into<String>, ty: Ty) -> Self {
        Self {
            expr: expr.into(),
            ty,
            ha: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
enum Token {
    Num(String),
    Text(String),
    Name(String),
    Op(&'static str),
}

#[derive(Debug, Clone, PartialEq)]
enum Ast {
    Num(String),
    Text(String),
    List(Vec<Ast>),
    Name(String),
    Call(String, Vec<Ast>),
    Field(Box<Ast>, String),
    Filter(Box<Ast>, String, Vec<Ast>),
    Not(Box<Ast>),
    Neg(Box<Ast>),
    Binary(&'static str, Box<Ast>, Box<Ast>),
}

/// The template inside `{{ … }}`, when that is all the text is.
pub(super) fn inner(text: &str) -> Option<&str> {
    let inner = text.trim().strip_prefix("{{")?.strip_suffix("}}")?;
    (!inner.contains("{{") && !inner.contains("}}") && !text.contains("{%")).then_some(inner)
}

const OPS: [&str; 18] = [
    "==", "!=", "<=", ">=", "<", ">", "+", "-", "*", "/", "(", ")", "[", "]", ",", "|", ".", "%",
];

fn tokens(text: &str) -> Result<Vec<Token>, String> {
    let chars: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c.is_whitespace() {
            i += 1;
        } else if c.is_ascii_digit() {
            let start = i;
            while i < chars.len() && (chars[i].is_ascii_digit() || chars[i] == '.') {
                i += 1;
            }
            let number: String = chars[start..i].iter().collect();
            if number.parse::<f64>().is_err() {
                return Err(format!("the number `{number}`"));
            }
            out.push(Token::Num(number));
        } else if c == '\'' || c == '"' {
            let start = i + 1;
            i += 1;
            while i < chars.len() && chars[i] != c {
                if chars[i] == '\\' {
                    return Err("text with an escape in it".to_owned());
                }
                i += 1;
            }
            if i >= chars.len() {
                return Err("text that is not closed".to_owned());
            }
            out.push(Token::Text(chars[start..i].iter().collect()));
            i += 1;
        } else if c.is_ascii_alphabetic() || c == '_' {
            let start = i;
            while i < chars.len() && (chars[i].is_ascii_alphanumeric() || chars[i] == '_') {
                i += 1;
            }
            out.push(Token::Name(chars[start..i].iter().collect()));
        } else {
            let rest: String = chars[i..chars.len().min(i + 2)].iter().collect();
            let Some(op) = OPS.iter().find(|op| rest.starts_with(**op)) else {
                return Err(format!("`{c}`"));
            };
            if *op == "%" {
                return Err("`%`".to_owned());
            }
            out.push(Token::Op(op));
            i += op.len();
        }
    }
    Ok(out)
}

struct Parser {
    tokens: Vec<Token>,
    at: usize,
}

impl Parser {
    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.at)
    }

    fn name_is(&self, name: &str) -> bool {
        matches!(self.peek(), Some(Token::Name(n)) if n == name)
    }

    fn op_is(&self, op: &str) -> bool {
        matches!(self.peek(), Some(Token::Op(o)) if *o == op)
    }

    fn expect(&mut self, op: &str) -> Result<(), String> {
        if self.op_is(op) {
            self.at += 1;
            Ok(())
        } else {
            Err(format!("a missing `{op}`"))
        }
    }

    fn or(&mut self) -> Result<Ast, String> {
        let mut left = self.and()?;
        while self.name_is("or") {
            self.at += 1;
            left = Ast::Binary("||", Box::new(left), Box::new(self.and()?));
        }
        Ok(left)
    }

    fn and(&mut self) -> Result<Ast, String> {
        let mut left = self.not()?;
        while self.name_is("and") {
            self.at += 1;
            left = Ast::Binary("&&", Box::new(left), Box::new(self.not()?));
        }
        Ok(left)
    }

    fn not(&mut self) -> Result<Ast, String> {
        if self.name_is("not") {
            self.at += 1;
            return Ok(Ast::Not(Box::new(self.not()?)));
        }
        self.compare()
    }

    fn compare(&mut self) -> Result<Ast, String> {
        let left = self.sum()?;
        for op in ["==", "!=", "<=", ">=", "<", ">"] {
            if self.op_is(op) {
                self.at += 1;
                let right = self.sum()?;
                if ["==", "!=", "<=", ">=", "<", ">"]
                    .iter()
                    .any(|op| self.op_is(op))
                {
                    return Err("comparisons in a chain".to_owned());
                }
                return Ok(Ast::Binary(op, Box::new(left), Box::new(right)));
            }
        }
        if self.name_is("in") || self.name_is("is") {
            return Err(format!(
                "`{}`",
                if self.name_is("in") { "in" } else { "is" }
            ));
        }
        Ok(left)
    }

    fn sum(&mut self) -> Result<Ast, String> {
        let mut left = self.product()?;
        loop {
            let op = if self.op_is("+") {
                "+"
            } else if self.op_is("-") {
                "-"
            } else {
                return Ok(left);
            };
            self.at += 1;
            left = Ast::Binary(op, Box::new(left), Box::new(self.product()?));
        }
    }

    fn product(&mut self) -> Result<Ast, String> {
        let mut left = self.unary()?;
        loop {
            let op = if self.op_is("*") {
                "*"
            } else if self.op_is("/") {
                "/"
            } else {
                return Ok(left);
            };
            self.at += 1;
            left = Ast::Binary(op, Box::new(left), Box::new(self.unary()?));
        }
    }

    fn unary(&mut self) -> Result<Ast, String> {
        if self.op_is("-") {
            self.at += 1;
            return Ok(Ast::Neg(Box::new(self.unary()?)));
        }
        self.filtered()
    }

    fn filtered(&mut self) -> Result<Ast, String> {
        let mut value = self.postfix()?;
        while self.op_is("|") {
            self.at += 1;
            let Some(Token::Name(name)) = self.peek().cloned() else {
                return Err("a filter with no name".to_owned());
            };
            self.at += 1;
            let args = if self.op_is("(") {
                self.at += 1;
                self.args(")")?
            } else {
                Vec::new()
            };
            value = Ast::Filter(Box::new(value), name, args);
        }
        Ok(value)
    }

    fn postfix(&mut self) -> Result<Ast, String> {
        let mut value = self.primary()?;
        loop {
            if self.op_is(".") {
                self.at += 1;
                let Some(Token::Name(name)) = self.peek().cloned() else {
                    return Err("a `.` with no name after it".to_owned());
                };
                self.at += 1;
                value = Ast::Field(Box::new(value), name);
            } else if self.op_is("(") {
                let Ast::Name(name) = value else {
                    return Err("a call on something that is not a function".to_owned());
                };
                self.at += 1;
                value = Ast::Call(name, self.args(")")?);
            } else if self.op_is("[") {
                return Err("`[…]` after a value".to_owned());
            } else {
                return Ok(value);
            }
        }
    }

    fn args(&mut self, close: &str) -> Result<Vec<Ast>, String> {
        let mut args = Vec::new();
        if self.op_is(close) {
            self.at += 1;
            return Ok(args);
        }
        loop {
            args.push(self.or()?);
            if self.op_is(",") {
                self.at += 1;
                continue;
            }
            self.expect(close)?;
            return Ok(args);
        }
    }

    fn primary(&mut self) -> Result<Ast, String> {
        let Some(token) = self.peek().cloned() else {
            return Err("an expression that ends too soon".to_owned());
        };
        self.at += 1;
        match token {
            Token::Num(n) => Ok(Ast::Num(n)),
            Token::Text(text) => Ok(Ast::Text(text)),
            Token::Name(name) => Ok(Ast::Name(name)),
            Token::Op("(") => {
                let inner = self.or()?;
                self.expect(")")?;
                Ok(inner)
            }
            Token::Op("[") => Ok(Ast::List(self.args("]")?)),
            Token::Op(op) => Err(format!("`{op}`")),
        }
    }
}

fn parse(text: &str) -> Result<Ast, String> {
    let mut parser = Parser {
        tokens: tokens(text)?,
        at: 0,
    };
    let ast = parser.or()?;
    match parser.peek() {
        None => Ok(ast),
        Some(Token::Op(op)) => Err(format!("`{op}`")),
        Some(Token::Name(name) | Token::Num(name) | Token::Text(name)) => Err(format!("`{name}`")),
    }
}

/// Text as an expression's literal.
fn quoted(text: &str) -> String {
    format!("'{}'", text.replace('\'', "\\'"))
}

impl Build<'_, '_> {
    /// A template that must hold or not, as an expression; `None` (and the reason said) when
    /// it is outside what Irori can say.
    pub(super) fn template(&mut self, text: &str) -> Option<String> {
        self.checked(text, |typed| match typed.ty {
            Ty::Bool => Ok(typed.expr),
            _ => Err("a value that is not true or false".to_owned()),
        })
    }

    /// A template that gives a value, as an expression and its type; `None` as above.
    pub(super) fn typed(&mut self, text: &str) -> Option<(String, Ty)> {
        self.checked(text, |typed| match typed.ty {
            Ty::State => Err("an entity's state as it is, without `| float`,".to_owned()),
            ty => Ok((typed.expr, ty)),
        })
    }

    fn checked<T>(
        &mut self,
        text: &str,
        take: impl FnOnce(Typed) -> Result<T, String>,
    ) -> Option<T> {
        let said = self.missing.len();
        let result = inner(text)
            .ok_or_else(|| "more than one `{{ … }}`, or a `{% … %}` block".to_owned())
            .and_then(parse)
            .and_then(|ast| self.emit(&ast))
            .and_then(take);
        match result {
            Ok(taken) => Some(taken),
            Err(why) => {
                // An entity it names that isn't in the home was said already.
                if self.missing.len() == said {
                    self.miss(format!(
                        "the template `{}`: Irori does not support {why} in a template",
                        super::clip(text, 120)
                    ));
                }
                None
            }
        }
    }

    fn emit(&mut self, ast: &Ast) -> Result<Typed, String> {
        match ast {
            Ast::Num(n) => Ok(Typed::of(n.clone(), Ty::Num)),
            Ast::Text(text) => Ok(Typed::of(quoted(text), Ty::Text)),
            Ast::Name(name) => match name.as_str() {
                "true" | "True" => Ok(Typed::of("true", Ty::Bool)),
                "false" | "False" => Ok(Typed::of("false", Ty::Bool)),
                _ => match self.fixed_variables.get(name).cloned() {
                    Some(value) => {
                        self.read_bare.insert(name.clone());
                        Ok(Typed::of(format!("var('{name}')"), ty_of(&value)))
                    }
                    None if self.templated_variables.contains(name) => Err(format!(
                        "the variable `{name}`, which is worked out by a template,"
                    )),
                    None => Err(format!("`{name}`")),
                },
            },
            Ast::List(_) => Err("a list outside `is_state`".to_owned()),
            Ast::Call(name, args) => self.function(name, args),
            Ast::Field(on, field) => match (&**on, field.as_str()) {
                (Ast::Call(now, args), "hour" | "minute") if now == "now" && args.is_empty() => {
                    Ok(Typed::of(format!("{field}()"), Ty::Num))
                }
                (Ast::Name(repeat), "index" | "first") if repeat == "repeat" => {
                    let Some(round) = self.repeats.last() else {
                        return Err(format!("`repeat.{field}` outside a `repeat`"));
                    };
                    Ok(if field == "index" {
                        Typed::of(format!("var('{round}')"), Ty::Num)
                    } else {
                        Typed::of(format!("var('{round}') == 1"), Ty::Bool)
                    })
                }
                _ => Err(match dotted(ast) {
                    Some(path) => format!("`{path}`"),
                    None => format!("the field `.{field}`"),
                }),
            },
            // A script's field, and what it is when the script isn't given one.
            Ast::Filter(value, filter, args)
                if matches!(filter.as_str(), "default" | "d")
                    && matches!(&**value, Ast::Name(name) if self.inputs.contains_key(name)) =>
            {
                let Ast::Name(name) = &**value else {
                    return Err(format!("the filter `{filter}`"));
                };
                let fallback = match args.as_slice() {
                    [Ast::Num(n)] => n.parse::<f64>().ok().map(|n| {
                        if n.fract() == 0.0 && n.abs() < 1e15 {
                            serde_json::json!(n as i64)
                        } else {
                            serde_json::json!(n)
                        }
                    }),
                    [Ast::Text(text)] => Some(serde_json::json!(text)),
                    [Ast::Name(name)] if name.eq_ignore_ascii_case("true") => {
                        Some(serde_json::json!(true))
                    }
                    [Ast::Name(name)] if name.eq_ignore_ascii_case("false") => {
                        Some(serde_json::json!(false))
                    }
                    _ => None,
                };
                let ty = self.fixed_variables.get(name).map(ty_of);
                let Some(fallback) = fallback.filter(|value| Some(ty_of(value)) == ty) else {
                    return Err(format!(
                        "`{name} | {filter}` with anything but one fixed value of the field's own type"
                    ));
                };
                self.fallbacks
                    .entry(name.clone())
                    .or_default()
                    .push(fallback);
                Ok(Typed::of(format!("var('{name}')"), ty.unwrap_or(Ty::Text)))
            }
            Ast::Filter(value, name, args) => {
                if !args.is_empty() {
                    return Err(format!(
                        "`{name}` with a default for an unavailable entity (Irori counts an unavailable entity as not holding)"
                    ));
                }
                let value = self.emit(value)?;
                match (name.as_str(), &value.ty) {
                    ("float", Ty::State) => {
                        let id = self.irori_id(value.ha.as_deref().unwrap_or(""))?;
                        Ok(Typed::of(format!("num('{id}')"), Ty::Num))
                    }
                    ("float", Ty::Num) => Ok(value),
                    ("int", _) => Err("`int`, which drops the fraction,".to_owned()),
                    _ => Err(format!("the filter `{name}`")),
                }
            }
            Ast::Not(inner) => {
                let inner = self.emit(inner)?;
                if inner.ty != Ty::Bool {
                    return Err("`not` on a value that is not true or false".to_owned());
                }
                if reads_entity(&inner.expr) {
                    return Err(UNAVAILABLE_NOT.to_owned());
                }
                Ok(Typed::of(format!("!({})", inner.expr), Ty::Bool))
            }
            Ast::Neg(inner) => {
                let inner = self.emit(inner)?;
                if inner.ty != Ty::Num {
                    return Err("`-` on a value that is not a number".to_owned());
                }
                Ok(Typed::of(format!("-({})", inner.expr), Ty::Num))
            }
            Ast::Binary(op, left, right) => self.binary(op, left, right),
        }
    }

    fn binary(&mut self, op: &'static str, left: &Ast, right: &Ast) -> Result<Typed, String> {
        // A state compared with one of Home Assistant's states, either way round.
        if op == "==" || op == "!=" {
            let state = match (left, right) {
                (Ast::Call(states, args), Ast::Text(wanted))
                | (Ast::Text(wanted), Ast::Call(states, args))
                    if states == "states" =>
                {
                    match args.as_slice() {
                        [Ast::Text(ha)] => Some((ha.clone(), wanted.clone())),
                        _ => None,
                    }
                }
                _ => None,
            };
            if let Some((ha, wanted)) = state {
                if op == "!=" {
                    return Err(UNAVAILABLE_NOT.to_owned());
                }
                return self.is_state(&ha, &[wanted]);
            }
        }
        // Dividing by zero is an error in Home Assistant and not in Irori.
        if op == "/" && !matches!(right, Ast::Num(n) if n.parse::<f64>().is_ok_and(|n| n != 0.0)) {
            return Err("`/` by anything but a number other than 0".to_owned());
        }
        let left = self.emit(left)?;
        let right = self.emit(right)?;
        match op {
            "&&" | "||" => {
                if left.ty != Ty::Bool || right.ty != Ty::Bool {
                    return Err("`and`/`or` on values that are not true or false".to_owned());
                }
                if op == "||" && left.expr.contains("num('") {
                    return Err("`or` after an entity's number (while it is unavailable, Home \
                                Assistant's template fails and Irori's would go on to the other side)"
                        .to_owned());
                }
                Ok(Typed::of(
                    format!("({}) {op} ({})", left.expr, right.expr),
                    Ty::Bool,
                ))
            }
            "+" | "-" | "*" | "/" => {
                if left.ty != Ty::Num || right.ty != Ty::Num {
                    return Err(format!("`{op}` on values that are not numbers"));
                }
                Ok(Typed::of(
                    format!("({}) {op} ({})", left.expr, right.expr),
                    Ty::Num,
                ))
            }
            "==" | "!=" => {
                if left.ty == Ty::State || right.ty == Ty::State {
                    return Err(
                        "a state compared with something other than a state written out".to_owned(),
                    );
                }
                if left.ty != right.ty {
                    return Err(format!("`{op}` on values of different kinds"));
                }
                if (op == "!=" || left.ty == Ty::Bool)
                    && (reads_entity(&left.expr) || reads_entity(&right.expr))
                {
                    return Err(UNAVAILABLE_NOT.to_owned());
                }
                Ok(Typed::of(
                    format!("{} {op} {}", grouped(&left.expr), grouped(&right.expr)),
                    Ty::Bool,
                ))
            }
            _ => {
                if left.ty != Ty::Num || right.ty != Ty::Num {
                    return Err(format!("`{op}` on values that are not numbers"));
                }
                Ok(Typed::of(
                    format!("{} {op} {}", grouped(&left.expr), grouped(&right.expr)),
                    Ty::Bool,
                ))
            }
        }
    }

    fn function(&mut self, name: &str, args: &[Ast]) -> Result<Typed, String> {
        match (name, args) {
            ("states", [Ast::Text(ha)]) => {
                // Read now, so an entity that isn't in the home is said as such.
                self.irori_id(ha)?;
                Ok(Typed {
                    expr: String::new(),
                    ty: Ty::State,
                    ha: Some(ha.clone()),
                })
            }
            ("is_state", [Ast::Text(ha), Ast::Text(state)]) => {
                self.is_state(ha, std::slice::from_ref(state))
            }
            ("is_state", [Ast::Text(ha), Ast::List(states)]) => {
                let states: Option<Vec<String>> = states
                    .iter()
                    .map(|state| match state {
                        Ast::Text(state) => Some(state.clone()),
                        _ => None,
                    })
                    .collect();
                let states = states.ok_or("`is_state` with a list that is not all text")?;
                self.is_state(ha, &states)
            }
            _ => Err(format!("`{name}(…)` written this way")),
        }
    }

    /// The Irori entity for Home Assistant's `ha`; said once when there is none.
    fn irori_id(&mut self, ha: &str) -> Result<String, String> {
        match self.entity(ha) {
            Some(entity) => Ok(entity.id.to_string()),
            None => Err(format!("`{ha}`")),
        }
    }

    /// Whether Home Assistant's `ha` is in any of `states`, as an expression.
    fn is_state(&mut self, ha: &str, states: &[String]) -> Result<Typed, String> {
        // Its state is the time of the last press in Home Assistant, and the type in Irori.
        if ha.starts_with("event.") {
            self.entity(ha);
            return Err(format!(
                "the state of `{ha}` (in Home Assistant it is the time of its last event, not the event's type)"
            ));
        }
        let Some(entity) = self.entity(ha).cloned() else {
            return Err(format!("`{ha}`"));
        };
        let id = &entity.id;
        let mut any = Vec::new();
        for state in states {
            let Some(value) = self.value(&entity, state) else {
                return Err(format!("the state `{state}` of `{ha}`"));
            };
            any.push(match (entity.capabilities.primary_shape(), value) {
                (Some(ValueShape::Bool), Value::Bool(true)) => format!("on('{id}')"),
                (Some(ValueShape::Bool), Value::Bool(false)) => format!("!on('{id}')"),
                (Some(ValueShape::Number), Value::Number(n)) => format!("num('{id}') == {n}"),
                (_, Value::String(text)) => format!("text('{id}') == {}", quoted(&text)),
                _ => return Err(format!("the state `{state}` of `{ha}`")),
            });
        }
        Ok(Typed::of(
            if any.len() == 1 {
                any.remove(0)
            } else {
                format!("({})", any.join(" || "))
            },
            Ty::Bool,
        ))
    }
}

/// The type of a fixed value.
fn ty_of(value: &Value) -> Ty {
    match value {
        Value::Bool(_) => Ty::Bool,
        Value::Number(_) => Ty::Num,
        _ => Ty::Text,
    }
}

/// An operand of a comparison, in parentheses when it is more than one value: every operator is
/// written with spaces around it.
fn grouped(expr: &str) -> String {
    if expr.contains(' ') {
        format!("({expr})")
    } else {
        expr.to_owned()
    }
}

/// `a.b.c`, when that is all `ast` is.
fn dotted(ast: &Ast) -> Option<String> {
    match ast {
        Ast::Name(name) => Some(name.clone()),
        Ast::Field(on, field) => Some(format!("{}.{field}", dotted(on)?)),
        _ => None,
    }
}

/// Why `not` and `!=` on what an entity reports are refused.
const UNAVAILABLE_NOT: &str = "`not`, `!=` or a comparison with true or false on an entity's state (while it is unavailable, \
 Home Assistant's would hold and Irori's would not)";

/// Whether an expression reads an entity: one that is unavailable makes it not hold.
fn reads_entity(expr: &str) -> bool {
    ["num('", "on('", "text('"]
        .iter()
        .any(|read| expr.contains(read))
}
