//! Word table expression parser. References are resolved by the containing table.

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Address {
    pub row: usize,
    pub col: usize,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Reference {
    Above,
    Below,
    Left,
    Right,
    Range(Address, Address),
}

fn address(s: &str) -> Option<Address> {
    let s = s.trim_start_matches('$');
    let first_digit = s.find(|c: char| c == '$' || c.is_ascii_digit())?;
    let (letters, digits) = s.split_at(first_digit);
    if letters.is_empty() {
        return None;
    }
    let mut col = 0usize;
    for c in letters.bytes() {
        if !c.is_ascii_alphabetic() {
            return None;
        }
        col = col
            .checked_mul(26)?
            .checked_add(usize::from(c.to_ascii_uppercase() - b'A' + 1))?;
    }
    let row = digits
        .trim_start_matches('$')
        .parse::<usize>()
        .ok()?
        .checked_sub(1)?;
    Some(Address { col: col - 1, row })
}

pub(super) fn number(s: &str) -> Option<f64> {
    let s = s.trim();
    let (s, factor) = if let Some(s) = s.strip_suffix('%') {
        (s, 0.01)
    } else {
        (s, 1.0)
    };
    let s = s.trim();
    let mut groups = s.split_whitespace().peekable();
    let first = groups.next()?.trim_start_matches(['+', '-', '\u{2212}']);
    if groups.peek().is_some()
        && (first.is_empty()
            || !first.bytes().all(|ch| ch.is_ascii_digit())
            || !groups.all(|group| take_digits(group) == 3))
    {
        return None;
    }
    let s: String = s
        .chars()
        .filter(|c| !c.is_whitespace())
        .map(|c| if c == '\u{2212}' { '-' } else { c })
        .collect();
    let s = if let Some((point, comma)) = s.rfind('.').zip(s.rfind(',')) {
        if comma > point {
            s.replace('.', "").replace(',', ".")
        } else {
            s.replace(',', "")
        }
    } else {
        s.replace(',', ".")
    };
    let v = s.parse::<f64>().ok()? * factor;
    v.is_finite().then_some(v)
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Token<'a> {
    Number(f64),
    Word(&'a str),
    Operator(Op),
    Open,
    Close,
    Sep,
    Colon,
    End,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Op {
    Add,
    Subtract,
    Multiply,
    Divide,
    Power,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

impl Op {
    fn precedence(self) -> (u8, u8) {
        match self {
            Self::Eq | Self::Ne | Self::Lt | Self::Le | Self::Gt | Self::Ge => (1, 2),
            Self::Add | Self::Subtract => (3, 4),
            Self::Multiply | Self::Divide => (5, 6),
            Self::Power => (9, 8),
        }
    }

    pub fn comparison(s: &str) -> Option<Self> {
        Some(match s {
            "=" | "==" => Self::Eq,
            "<>" | "!=" => Self::Ne,
            "<" => Self::Lt,
            "<=" => Self::Le,
            ">" => Self::Gt,
            ">=" => Self::Ge,
            _ => return None,
        })
    }

    pub fn compare<T: PartialOrd>(self, left: T, right: T) -> Option<bool> {
        Some(match self {
            Self::Eq => left == right,
            Self::Ne => left != right,
            Self::Lt => left < right,
            Self::Le => left <= right,
            Self::Gt => left > right,
            Self::Ge => left >= right,
            _ => return None,
        })
    }

    fn apply(self, a: f64, b: f64) -> Option<f64> {
        let value = match self {
            Self::Add => a + b,
            Self::Subtract => a - b,
            Self::Multiply => a * b,
            Self::Divide if b != 0.0 => a / b,
            Self::Divide => return None,
            Self::Power => a.powf(b),
            _ => {
                if self.compare(a, b)? {
                    1.0
                } else {
                    0.0
                }
            }
        };
        value.is_finite().then_some(value)
    }
}

fn take_digits(s: &str) -> usize {
    s.bytes().take_while(u8::is_ascii_digit).count()
}

fn numeric_end(s: &str, decimal_comma: bool) -> usize {
    let mut i = take_digits(s);
    let mut grouped = false;
    if i > 0 {
        loop {
            let under = s[i..].chars().next();
            let Some(gap @ (' ' | '\u{00A0}' | '\u{202F}')) = under else {
                break;
            };
            let from = i + gap.len_utf8();
            let n = take_digits(&s[from..]);
            if n != 3 {
                break;
            }
            i = from + n;
            grouped = true;
        }
    }
    if let Some(decimal) = s.as_bytes().get(i) {
        if *decimal == b'.' || *decimal == b',' && (decimal_comma || grouped) {
            let digits = take_digits(&s[i + 1..]);
            if *decimal == b'.' || digits != 0 {
                i += 1 + digits;
            }
        }
    }
    // Scientific notation in numeric OOXML caches.
    if matches!(s.as_bytes().get(i), Some(b'e' | b'E')) {
        let mut at = i + 1;
        if matches!(s.as_bytes().get(at), Some(b'+' | b'-')) {
            at += 1;
        }
        let digits = take_digits(&s[at..]);
        if digits > 0 {
            i = at + digits;
        }
    }
    i
}

fn tokenize(s: &str, decimal_comma: bool) -> Option<Vec<Token<'_>>> {
    let mut tokens = Vec::new();
    let mut rest = s.trim_start();
    while !rest.is_empty() {
        if tokens.len() >= 1024 {
            return None;
        }
        let first = rest.chars().next()?;
        let len;
        let token = if first.is_ascii_digit() || first == '.' {
            len = numeric_end(rest, decimal_comma);
            Token::Number(number(&rest[..len])?)
        } else if first.is_ascii_alphabetic() || first == '$' {
            len = rest
                .bytes()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == b'$' || *c == b'_')
                .count();
            Token::Word(&rest[..len])
        } else {
            len = if rest.starts_with("<=")
                || rest.starts_with(">=")
                || rest.starts_with("<>")
                || rest.starts_with("!=")
                || rest.starts_with("==")
            {
                2
            } else {
                first.len_utf8()
            };
            match first {
                '(' => Token::Open,
                ')' => Token::Close,
                ',' | ';' => Token::Sep,
                ':' => Token::Colon,
                '+' => Token::Operator(Op::Add),
                '-' | '\u{2212}' => Token::Operator(Op::Subtract),
                '*' => Token::Operator(Op::Multiply),
                '/' => Token::Operator(Op::Divide),
                '^' => Token::Operator(Op::Power),
                _ => Token::Operator(Op::comparison(&rest[..len])?),
            }
        };
        tokens.push(token);
        rest = rest[len..].trim_start();
    }
    tokens.push(Token::End);
    Some(tokens)
}

#[derive(Debug)]
enum Function {
    Sum,
    Average,
    Count,
    Min,
    Max,
    Product,
    Abs,
    Round,
    Int,
    If,
}

impl Function {
    fn parse(s: &str, count: usize) -> Option<Self> {
        match s.to_ascii_uppercase().as_str() {
            "SUM" if count > 0 => Some(Self::Sum),
            "AVERAGE" if count > 0 => Some(Self::Average),
            "COUNT" if count > 0 => Some(Self::Count),
            "MIN" if count > 0 => Some(Self::Min),
            "MAX" if count > 0 => Some(Self::Max),
            "PRODUCT" if count > 0 => Some(Self::Product),
            "ABS" if count == 1 => Some(Self::Abs),
            "ROUND" if count == 2 => Some(Self::Round),
            "INT" if count == 1 => Some(Self::Int),
            "IF" if count == 3 => Some(Self::If),
            _ => None,
        }
    }
}

#[derive(Debug)]
enum Expr {
    Number(f64),
    Reference(Reference),
    Negate(Box<Self>),
    Binary(Op, Box<Self>, Box<Self>),
    Call(Function, Vec<Self>),
}

struct Parser<'a> {
    tokens: Vec<Token<'a>>,
    pos: usize,
}

impl<'a> Parser<'a> {
    fn peek(&self) -> Token<'a> {
        self.tokens.get(self.pos).copied().unwrap_or(Token::End)
    }

    fn take(&mut self) -> Token<'a> {
        let token = self.peek();
        self.pos += 1;
        token
    }

    fn expression(&mut self, lower: u8, depth: usize) -> Option<Expr> {
        if depth > 64 {
            return None;
        }
        let mut left = match self.take() {
            Token::Number(n) => Expr::Number(n),
            Token::Operator(Op::Subtract) => Expr::Negate(Box::new(self.expression(7, depth + 1)?)),
            Token::Operator(Op::Add) => self.expression(7, depth + 1)?,
            Token::Open => {
                let expression = self.expression(0, depth + 1)?;
                if self.take() != Token::Close {
                    return None;
                }
                expression
            }
            Token::Word(word) if self.peek() == Token::Open => {
                self.take();
                let mut args = Vec::new();
                if self.peek() != Token::Close {
                    loop {
                        args.push(self.expression(0, depth + 1)?);
                        if self.peek() != Token::Sep {
                            break;
                        }
                        self.take();
                    }
                }
                if self.take() != Token::Close {
                    return None;
                }
                Expr::Call(Function::parse(word, args.len())?, args)
            }
            Token::Word(word) if word.eq_ignore_ascii_case("TRUE") => Expr::Number(1.0),
            Token::Word(word) if word.eq_ignore_ascii_case("FALSE") => Expr::Number(0.0),
            Token::Word(word) => {
                let reference = match word.to_ascii_uppercase().as_str() {
                    "ABOVE" => Reference::Above,
                    "BELOW" => Reference::Below,
                    "LEFT" => Reference::Left,
                    "RIGHT" => Reference::Right,
                    _ => {
                        let start = address(word)?;
                        let end = if self.peek() == Token::Colon {
                            self.take();
                            let Token::Word(end) = self.take() else {
                                return None;
                            };
                            address(end)?
                        } else {
                            start
                        };
                        Reference::Range(start, end)
                    }
                };
                Expr::Reference(reference)
            }
            _ => return None,
        };
        loop {
            let Token::Operator(operator) = self.peek() else {
                break;
            };
            let (lo, hi) = operator.precedence();
            if lo < lower {
                break;
            }
            self.take();
            let right = self.expression(hi, depth + 1)?;
            left = Expr::Binary(operator, Box::new(left), Box::new(right));
        }
        Some(left)
    }
}

fn eval(
    expr: &Expr,
    read_ref: &mut impl FnMut(Reference) -> Option<Vec<f64>>,
    depth: usize,
) -> Option<f64> {
    if depth > 128 {
        return None;
    }
    match expr {
        Expr::Number(n) => Some(*n),
        Expr::Reference(reference) => {
            let values = read_ref(*reference)?;
            (values.len() == 1).then(|| values[0])
        }
        Expr::Negate(inner) => Some(-eval(inner, read_ref, depth + 1)?),
        Expr::Binary(op, left, right) => op.apply(
            eval(left, read_ref, depth + 1)?,
            eval(right, read_ref, depth + 1)?,
        ),
        Expr::Call(kind, args) => {
            let d = depth + 1;
            let result = match kind {
                Function::If => {
                    let condition = eval(&args[0], read_ref, d)?;
                    eval(&args[if condition != 0.0 { 1 } else { 2 }], read_ref, d)?
                }
                Function::Abs => eval(&args[0], read_ref, d)?.abs(),
                Function::Int => eval(&args[0], read_ref, d)?.floor(),
                Function::Round => {
                    let value = eval(&args[0], read_ref, d)?;
                    let places = eval(&args[1], read_ref, d)?.trunc();
                    if !(-100.0..=100.0).contains(&places) {
                        return None;
                    }
                    let factor = 10f64.powi(places as i32);
                    (value * factor).round() / factor
                }
                _ => {
                    let mut vals = Vec::new();
                    for a in args {
                        if let Expr::Reference(r) = a {
                            vals.extend(read_ref(*r)?);
                        } else {
                            vals.push(eval(a, read_ref, d)?);
                        }
                    }
                    match kind {
                        Function::Sum => vals.iter().sum(),
                        Function::Average if !vals.is_empty() => {
                            vals.iter().sum::<f64>() / vals.len() as f64
                        }
                        Function::Count => vals.len() as f64,
                        Function::Min => vals.into_iter().reduce(f64::min)?,
                        Function::Max => vals.into_iter().reduce(f64::max)?,
                        Function::Product if !vals.is_empty() => vals.into_iter().product(),
                        _ => return None,
                    }
                }
            };
            result.is_finite().then_some(result)
        }
    }
}

pub(super) fn calculate(
    source: &str,
    mut read_ref: impl FnMut(Reference) -> Option<Vec<f64>>,
) -> Option<f64> {
    let parse = |comma| {
        let mut p = Parser {
            tokens: tokenize(source, comma)?,
            pos: 0,
        };
        let expr = p.expression(0, 0)?;
        (p.peek() == Token::End).then_some(expr)
    };
    let localized = source.contains(';');
    let expr = parse(localized).or_else(|| (!localized).then(|| parse(true)).flatten())?;
    eval(&expr, &mut read_ref, 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scalar(source: &str) -> Option<f64> {
        calculate(source, |_| None)
    }

    #[test]
    fn arithmetic_obeys_precedence_and_parentheses() {
        assert_eq!(scalar("2+3*(8-5)/3"), Some(5.0));
        assert_eq!(scalar("-2^2+(-2)^2"), Some(0.0));
        assert_eq!(scalar("2^-2"), Some(0.25));
    }

    #[test]
    fn chained_powers_associate_right() {
        assert_eq!(scalar("2^3^2"), Some(512.0));
    }

    #[test]
    fn word_aggregates_ignore_case_and_accept_multiple_arguments() {
        assert_eq!(scalar("sum(1,3,5)+average(2,8)+COUNT(1,2)"), Some(16.0));
        assert_eq!(scalar("min(9,2,7)+max(9,2,7)+product(2,3,4)"), Some(35.0));
    }

    #[test]
    fn rounding_integer_and_absolute_functions_chain() {
        assert_eq!(scalar("ABS(INT(-1.1)) + ROUND(12.375,2)"), Some(14.38));
        assert_eq!(scalar("ROUND(623,-2)"), Some(600.0));
    }

    #[test]
    fn if_evaluates_only_the_selected_branch() {
        assert_eq!(scalar("IF(TRUE = 1,IF(2<>3,7,1/0),1/0)"), Some(7.0));
        assert_eq!(scalar("IF(3<=2,1/0,9)"), Some(9.0));
    }

    #[test]
    fn decimal_commas_and_grouped_spaces_are_supported() {
        assert_eq!(scalar("1 234,56 + 1234.56"), Some(2469.12));
        assert_eq!(scalar("SUM(0,25;0,75)"), Some(1.0));
        assert_eq!(scalar("0,25+0.75"), Some(1.0));
        assert_eq!(number("−2\u{202f}345,50"), Some(-2345.5));
        assert_eq!(number("1 2"), None);
    }

    #[test]
    fn spreadsheet_reference_coordinates_are_zero_based() {
        assert_eq!(
            calculate("SUM($B$2:D5)", |r| {
                assert_eq!(
                    r,
                    Reference::Range(Address { row: 1, col: 1 }, Address { row: 4, col: 3 })
                );
                Some(vec![3.0, 4.0])
            }),
            Some(7.0)
        );
        assert_eq!(address("AA3"), Some(Address { row: 2, col: 26 }));
        assert_eq!(address("A0"), None);
    }

    #[test]
    fn malformed_or_nonfinite_results_are_unavailable() {
        for expression in [
            "1/0",
            "AVERAGE()",
            "ROUND(6,101)",
            "1e99^100",
            "SUM(1,",
            "7 8",
        ] {
            assert_eq!(scalar(expression), None, "{expression}");
        }
    }
}
