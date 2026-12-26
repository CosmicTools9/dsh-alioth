//! 安全算术求值器（change add-evaluation-formula-api）
//!
//! 文法（只接受算术，绝不执行 SQL / 字符串 / 赋值）：
//! ```text
//! expr    := term (('+' | '-') term)*
//! term    := factor (('*' | '/') factor)*
//! factor  := ['-'] primary
//! primary := number | ident | ident '(' expr (',' expr)* ')' | '(' expr ')'
//! ```
//! 函数：`min`/`max`（二元）、`abs`/`round`（一元）。
//! 数值一律 `rust_decimal`，不引入浮点。

use std::collections::BTreeMap;

use rust_decimal::Decimal;

/// 递归深度上限：防止深层嵌套把解析拖成栈溢出。
const MAX_DEPTH: usize = 32;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExprError {
    Empty,
    InvalidCharacter(char),
    UnexpectedEnd,
    UnexpectedToken(char),
    UnknownVariable(String),
    UnknownFunction(String),
    ArityMismatch(&'static str),
    DivisionByZero,
    TooComplex,
}

impl ExprError {
    /// 稳定的错误码（HTTP 400 的 `code` 字段）。
    pub fn code(&self) -> &'static str {
        match self {
            Self::Empty => "EXPRESSION_EMPTY",
            Self::InvalidCharacter(_)
            | Self::UnexpectedEnd
            | Self::UnexpectedToken(_)
            | Self::ArityMismatch(_)
            | Self::TooComplex => "EXPRESSION_INVALID",
            Self::UnknownVariable(_) => "UNKNOWN_VARIABLE",
            Self::UnknownFunction(_) => "UNKNOWN_FUNCTION",
            Self::DivisionByZero => "DIVISION_BY_ZERO",
        }
    }

    pub fn detail(&self) -> String {
        match self {
            Self::Empty => "表达式为空".to_string(),
            Self::InvalidCharacter(c) => {
                format!("非法字符 `{c}`（只允许数字、标识符、+ - * / ( ) ,）")
            }
            Self::UnexpectedEnd => "表达式意外结束".to_string(),
            Self::UnexpectedToken(c) => format!("意外记号 `{c}`"),
            Self::UnknownVariable(name) => format!("未知变量 `{name}`"),
            Self::UnknownFunction(name) => format!("未知函数 `{name}`"),
            Self::ArityMismatch(name) => format!("函数 `{name}` 参数个数不符"),
            Self::DivisionByZero => "除数为零".to_string(),
            Self::TooComplex => "表达式嵌套过深".to_string(),
        }
    }
}

/// 对表达式求值；`inputs` 提供变量到十进制值的映射。
pub fn evaluate(
    expression: &str,
    inputs: &BTreeMap<String, Decimal>,
) -> Result<Decimal, ExprError> {
    let chars: Vec<char> = expression.chars().collect();
    if chars.iter().all(|c| c.is_whitespace()) {
        return Err(ExprError::Empty);
    }
    let mut parser = Parser {
        chars,
        pos: 0,
        inputs,
        depth: 0,
    };
    let value = parser.expr()?;
    parser.skip_ws();
    if parser.pos < parser.chars.len() {
        return Err(ExprError::UnexpectedToken(parser.chars[parser.pos]));
    }
    Ok(value)
}

struct Parser<'a> {
    chars: Vec<char>,
    pos: usize,
    inputs: &'a BTreeMap<String, Decimal>,
    depth: usize,
}

impl<'a> Parser<'a> {
    fn skip_ws(&mut self) {
        while self.pos < self.chars.len() && self.chars[self.pos].is_whitespace() {
            self.pos += 1;
        }
    }

    fn peek(&mut self) -> Option<char> {
        self.skip_ws();
        self.chars.get(self.pos).copied()
    }

    fn expr(&mut self) -> Result<Decimal, ExprError> {
        let mut value = self.term()?;
        loop {
            match self.peek() {
                Some('+') => {
                    self.pos += 1;
                    value += self.term()?;
                }
                Some('-') => {
                    self.pos += 1;
                    value -= self.term()?;
                }
                _ => return Ok(value),
            }
        }
    }

    fn term(&mut self) -> Result<Decimal, ExprError> {
        let mut value = self.factor()?;
        loop {
            match self.peek() {
                Some('*') => {
                    self.pos += 1;
                    value *= self.factor()?;
                }
                Some('/') => {
                    self.pos += 1;
                    let divisor = self.factor()?;
                    if divisor.is_zero() {
                        return Err(ExprError::DivisionByZero);
                    }
                    value /= divisor;
                }
                _ => return Ok(value),
            }
        }
    }

    fn factor(&mut self) -> Result<Decimal, ExprError> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err(ExprError::TooComplex);
        }
        let result = self.factor_inner();
        self.depth -= 1;
        result
    }

    fn factor_inner(&mut self) -> Result<Decimal, ExprError> {
        match self.peek() {
            Some('-') => {
                self.pos += 1;
                Ok(-self.factor()?)
            }
            Some('+') => {
                self.pos += 1;
                self.factor()
            }
            Some('(') => {
                self.pos += 1;
                let value = self.expr()?;
                match self.peek() {
                    Some(')') => {
                        self.pos += 1;
                        Ok(value)
                    }
                    Some(c) => Err(ExprError::UnexpectedToken(c)),
                    None => Err(ExprError::UnexpectedEnd),
                }
            }
            Some(c) if c.is_ascii_digit() || c == '.' => self.number(),
            Some(c) if c.is_alphabetic() || c == '_' => self.identifier(),
            Some(c) => Err(ExprError::InvalidCharacter(c)),
            None => Err(ExprError::UnexpectedEnd),
        }
    }

    fn number(&mut self) -> Result<Decimal, ExprError> {
        let start = self.pos;
        while let Some(c) = self.chars.get(self.pos).copied() {
            if c.is_ascii_digit() || c == '.' {
                self.pos += 1;
            } else {
                break;
            }
        }
        let raw: String = self.chars[start..self.pos].iter().collect();
        raw.parse::<Decimal>()
            .map_err(|_| ExprError::UnexpectedToken(raw.chars().next().unwrap_or('0')))
    }

    fn identifier(&mut self) -> Result<Decimal, ExprError> {
        let start = self.pos;
        while let Some(c) = self.chars.get(self.pos).copied() {
            if c.is_alphanumeric() || c == '_' {
                self.pos += 1;
            } else {
                break;
            }
        }
        let name: String = self.chars[start..self.pos].iter().collect();
        if self.peek() == Some('(') {
            self.pos += 1;
            let value = self.call(&name)?;
            match self.peek() {
                Some(')') => {
                    self.pos += 1;
                    Ok(value)
                }
                Some(c) => Err(ExprError::UnexpectedToken(c)),
                None => Err(ExprError::UnexpectedEnd),
            }
        } else {
            self.inputs
                .get(&name)
                .copied()
                .ok_or(ExprError::UnknownVariable(name))
        }
    }

    fn call(&mut self, name: &str) -> Result<Decimal, ExprError> {
        let mut args = Vec::new();
        if self.peek() == Some(')') {
            return Err(ExprError::ArityMismatch(leak(name)));
        }
        loop {
            args.push(self.expr()?);
            match self.peek() {
                Some(',') => {
                    self.pos += 1;
                }
                _ => break,
            }
        }
        match (name, args.as_slice()) {
            ("min", [a, b]) => Ok(*a.min(b)),
            ("max", [a, b]) => Ok(*a.max(b)),
            ("abs", [a]) => Ok(a.abs()),
            ("round", [a]) => Ok(
                a.round_dp_with_strategy(0, rust_decimal::RoundingStrategy::MidpointAwayFromZero)
            ),
            ("min" | "max" | "abs" | "round", _) => Err(ExprError::ArityMismatch(leak(name))),
            _ => Err(ExprError::UnknownFunction(name.to_string())),
        }
    }
}

/// 函数名来自用户输入，但错误码只需要一个静态标识；这里固定映射到已知集合。
fn leak(name: &str) -> &'static str {
    match name {
        "min" => "min",
        "max" => "max",
        "abs" => "abs",
        "round" => "round",
        _ => "unknown",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inputs(pairs: &[(&str, &str)]) -> BTreeMap<String, Decimal> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_string(), v.parse().unwrap()))
            .collect()
    }

    #[test]
    fn evaluates_arithmetic_with_variables() {
        let env = inputs(&[("ammo", "12")]);
        let value = evaluate("ammo * 0.25", &env).unwrap();
        assert_eq!(value.normalize().to_string(), "3");
    }

    #[test]
    fn honours_precedence_and_parentheses() {
        let env = inputs(&[]);
        assert_eq!(evaluate("1 + 2 * 3", &env).unwrap().to_string(), "7");
        assert_eq!(evaluate("(1 + 2) * 3", &env).unwrap().to_string(), "9");
        assert_eq!(evaluate("-(2 - 5)", &env).unwrap().to_string(), "3");
    }

    #[test]
    fn supports_functions() {
        let env = inputs(&[("a", "2.5"), ("b", "7")]);
        assert_eq!(evaluate("min(a, b)", &env).unwrap().to_string(), "2.5");
        assert_eq!(evaluate("max(a, b)", &env).unwrap().to_string(), "7");
        assert_eq!(evaluate("abs(-a)", &env).unwrap().to_string(), "2.5");
        assert_eq!(evaluate("round(a)", &env).unwrap().to_string(), "3");
    }

    #[test]
    fn rejects_non_arithmetic_tokens() {
        let env = inputs(&[("a", "1")]);
        assert_eq!(
            evaluate("1; DROP TABLE isahl.zc_id_event", &env)
                .unwrap_err()
                .code(),
            "EXPRESSION_INVALID"
        );
        assert_eq!(
            evaluate("'literal'", &env).unwrap_err().code(),
            "EXPRESSION_INVALID"
        );
    }

    #[test]
    fn rejects_unknown_names_and_zero_division() {
        let env = inputs(&[]);
        assert_eq!(
            evaluate("ammo * 2", &env).unwrap_err().code(),
            "UNKNOWN_VARIABLE"
        );
        assert_eq!(
            evaluate("power(2, 3)", &env).unwrap_err().code(),
            "UNKNOWN_FUNCTION"
        );
        assert_eq!(
            evaluate("1 / 0", &env).unwrap_err().code(),
            "DIVISION_BY_ZERO"
        );
    }

    #[test]
    fn rejects_empty_expression() {
        let env = inputs(&[]);
        assert_eq!(
            evaluate("   ", &env).unwrap_err().code(),
            "EXPRESSION_EMPTY"
        );
    }
}
