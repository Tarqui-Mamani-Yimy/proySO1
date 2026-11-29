//! Arithmetic expression evaluator for $((expr)).
//!
//! Implements POSIX shell arithmetic: integer-only, C-like operators.
//! Recursive-descent parser replacing dash's yacc-generated arith_yacc.c.
//!
//! Supported operators (by precedence, low to high):
//!
//! ```text
//!   = *= /= %= += -= <<= >>= &= ^= |=  (assignment)
//!   ?:                                    (ternary)
//!   ||                                    (logical or)
//!   &&                                    (logical and)
//!   |                                     (bitwise or)
//!   ^                                     (bitwise xor)
//!   &                                     (bitwise and)
//!   == !=                                 (equality)
//!   < <= > >=                             (relational)
//!   << >>                                 (shift)
//!   + -                                   (additive)
//!   * / %                                 (multiplicative)
//!   ! ~ + - (unary)                       (unary)
//! ```

use crate::error::ExitStatus;
use crate::var::Variables;

pub fn eval_arith(
    expr: &str,
    vars: &mut Variables,
    exit_status: ExitStatus,
    shell_pid: u32,
) -> Result<i64, String> {
    let tokens = tokenize(expr)?;
    let mut parser = ArithParser {
        tokens,
        pos: 0,
        vars,
        exit_status,
        shell_pid,
        noeval: false,
    };
    let result = parser.parse_expr()?;
    if parser.pos < parser.tokens.len() {
        return Err(format!("unexpected token: {:?}", parser.tokens[parser.pos]));
    }
    Ok(result)
}

/// Parse an integer prefix the way C `strtoimax(s, &end, 0)` does: optional
/// leading whitespace and sign, then `0x`/`0X` hex, a leading `0` octal, or
/// decimal. Returns the value (`None` when it overflows `i64`) and the number
/// of bytes consumed, which is 0 when no digit was read.
pub(crate) fn parse_c_integer(s: &str) -> (Option<i64>, usize) {
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() && is_c_space(bytes[i]) {
        i += 1;
    }
    let negative = match bytes.get(i) {
        Some(b'-') => {
            i += 1;
            true
        }
        Some(b'+') => {
            i += 1;
            false
        }
        _ => false,
    };
    let radix = match (bytes.get(i), bytes.get(i + 1), bytes.get(i + 2)) {
        (Some(b'0'), Some(b'x' | b'X'), Some(digit)) if digit.is_ascii_hexdigit() => {
            i += 2;
            16
        }
        (Some(b'0'), _, _) => 8,
        _ => 10,
    };
    let digits_start = i;
    let mut magnitude: u128 = 0;
    while let Some(digit) = bytes.get(i).and_then(|b| (*b as char).to_digit(radix)) {
        // Saturate well above i64's range so huge inputs cannot overflow.
        magnitude = (magnitude * u128::from(radix) + u128::from(digit)).min(u128::from(u64::MAX));
        i += 1;
    }
    if i == digits_start {
        return (Some(0), 0);
    }
    let value = if negative {
        0i128.checked_sub(magnitude as i128)
    } else {
        Some(magnitude as i128)
    };
    (value.and_then(|v| i64::try_from(v).ok()), i)
}

/// The integer value of a whole variable value, as dash's `atomax(s, 0)`
/// reads it for arithmetic: blank is 0, trailing blanks are allowed, and
/// anything else after the number (or an overflow) is not a number.
pub(crate) fn shell_integer_value(s: &str) -> Option<i64> {
    let (value, consumed) = parse_c_integer(s);
    if s.as_bytes()[consumed..].iter().all(|b| is_c_space(*b)) {
        value
    } else {
        None
    }
}

fn is_c_space(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\n' | 0x0b | 0x0c | b'\r')
}

#[derive(Debug, Clone, PartialEq)]
enum ArithToken {
    Num(i64),
    Var(String),
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    LParen,
    RParen,
    Eq, // ==
    Ne, // !=
    Lt,
    Le, // <=
    Gt,
    Ge,        // >=
    And,       // &&
    Or,        // ||
    BitAnd,    // &
    BitOr,     // |
    BitXor,    // ^
    Shl,       // <<
    Shr,       // >>
    Not,       // !
    BitNot,    // ~
    Assign,    // =
    Question,  // ?
    Colon,     // :
    AddAssign, // +=
    SubAssign, // -=
    MulAssign, // *=
    DivAssign, // /=
    ModAssign, // %=
    ShlAssign, // <<=
    ShrAssign, // >>=
    AndAssign, // &=
    OrAssign,  // |=
    XorAssign, // ^=
}

fn tokenize(expr: &str) -> Result<Vec<ArithToken>, String> {
    let chars: Vec<char> = expr.chars().collect();
    let mut tokens = Vec::new();
    let mut i = 0;

    while i < chars.len() {
        match chars[i] {
            ' ' | '\t' | '\n' => i += 1,
            '0'..='9' => {
                // Like dash, read the longest C integer prefix (`0x` hex, a
                // leading `0` octal, else decimal); a following digit such as
                // the `8` of `08` becomes its own token and fails to parse.
                let start = i;
                while i < chars.len() && chars[i].is_ascii_alphanumeric() {
                    i += 1;
                }
                let run: String = chars[start..i].iter().collect();
                let (value, consumed) = parse_c_integer(&run);
                let n = value.ok_or_else(|| format!("invalid number: {run}"))?;
                i = start + consumed;
                tokens.push(ArithToken::Num(n));
            }
            c if c == '_' || c.is_ascii_alphabetic() => {
                let start = i;
                while i < chars.len() && (chars[i] == '_' || chars[i].is_ascii_alphanumeric()) {
                    i += 1;
                }
                let name: String = chars[start..i].iter().collect();
                tokens.push(ArithToken::Var(name));
            }
            '+' => {
                i += 1;
                if i < chars.len() && chars[i] == '=' {
                    i += 1;
                    tokens.push(ArithToken::AddAssign);
                } else {
                    tokens.push(ArithToken::Plus);
                }
            }
            '-' => {
                i += 1;
                if i < chars.len() && chars[i] == '=' {
                    i += 1;
                    tokens.push(ArithToken::SubAssign);
                } else {
                    tokens.push(ArithToken::Minus);
                }
            }
            '*' => {
                i += 1;
                if i < chars.len() && chars[i] == '=' {
                    i += 1;
                    tokens.push(ArithToken::MulAssign);
                } else {
                    tokens.push(ArithToken::Star);
                }
            }
            '/' => {
                i += 1;
                if i < chars.len() && chars[i] == '=' {
                    i += 1;
                    tokens.push(ArithToken::DivAssign);
                } else {
                    tokens.push(ArithToken::Slash);
                }
            }
            '%' => {
                i += 1;
                if i < chars.len() && chars[i] == '=' {
                    i += 1;
                    tokens.push(ArithToken::ModAssign);
                } else {
                    tokens.push(ArithToken::Percent);
                }
            }
            '(' => {
                i += 1;
                tokens.push(ArithToken::LParen);
            }
            ')' => {
                i += 1;
                tokens.push(ArithToken::RParen);
            }
            '=' => {
                i += 1;
                if i < chars.len() && chars[i] == '=' {
                    i += 1;
                    tokens.push(ArithToken::Eq);
                } else {
                    tokens.push(ArithToken::Assign);
                }
            }
            '!' => {
                i += 1;
                if i < chars.len() && chars[i] == '=' {
                    i += 1;
                    tokens.push(ArithToken::Ne);
                } else {
                    tokens.push(ArithToken::Not);
                }
            }
            '<' => {
                i += 1;
                if i < chars.len() && chars[i] == '=' {
                    i += 1;
                    tokens.push(ArithToken::Le);
                } else if i < chars.len() && chars[i] == '<' {
                    i += 1;
                    if i < chars.len() && chars[i] == '=' {
                        i += 1;
                        tokens.push(ArithToken::ShlAssign);
                    } else {
                        tokens.push(ArithToken::Shl);
                    }
                } else {
                    tokens.push(ArithToken::Lt);
                }
            }
            '>' => {
                i += 1;
                if i < chars.len() && chars[i] == '=' {
                    i += 1;
                    tokens.push(ArithToken::Ge);
                } else if i < chars.len() && chars[i] == '>' {
                    i += 1;
                    if i < chars.len() && chars[i] == '=' {
                        i += 1;
                        tokens.push(ArithToken::ShrAssign);
                    } else {
                        tokens.push(ArithToken::Shr);
                    }
                } else {
                    tokens.push(ArithToken::Gt);
                }
            }
            '&' => {
                i += 1;
                if i < chars.len() && chars[i] == '&' {
                    i += 1;
                    tokens.push(ArithToken::And);
                } else if i < chars.len() && chars[i] == '=' {
                    i += 1;
                    tokens.push(ArithToken::AndAssign);
                } else {
                    tokens.push(ArithToken::BitAnd);
                }
            }
            '|' => {
                i += 1;
                if i < chars.len() && chars[i] == '|' {
                    i += 1;
                    tokens.push(ArithToken::Or);
                } else if i < chars.len() && chars[i] == '=' {
                    i += 1;
                    tokens.push(ArithToken::OrAssign);
                } else {
                    tokens.push(ArithToken::BitOr);
                }
            }
            '^' => {
                i += 1;
                if i < chars.len() && chars[i] == '=' {
                    i += 1;
                    tokens.push(ArithToken::XorAssign);
                } else {
                    tokens.push(ArithToken::BitXor);
                }
            }
            '~' => {
                i += 1;
                tokens.push(ArithToken::BitNot);
            }
            '?' => {
                i += 1;
                tokens.push(ArithToken::Question);
            }
            ':' => {
                i += 1;
                tokens.push(ArithToken::Colon);
            }
            c => return Err(format!("unexpected character in arithmetic: '{c}'")),
        }
    }

    Ok(tokens)
}

struct ArithParser<'a> {
    tokens: Vec<ArithToken>,
    pos: usize,
    vars: &'a mut Variables,
    exit_status: ExitStatus,
    shell_pid: u32,
    /// When true, parse expressions but don't execute side effects (assignments).
    /// Used for short-circuit evaluation of ternary and logical operators.
    noeval: bool,
}

impl<'a> ArithParser<'a> {
    fn peek(&self) -> Option<&ArithToken> {
        self.tokens.get(self.pos)
    }

    fn advance(&mut self) -> Option<&ArithToken> {
        let tok = self.tokens.get(self.pos);
        if tok.is_some() {
            self.pos += 1;
        }
        tok
    }

    fn expect(&mut self, expected: &ArithToken) -> Result<(), String> {
        match self.advance() {
            Some(tok) if tok == expected => Ok(()),
            Some(tok) => Err(format!("expected {expected:?}, got {tok:?}")),
            None => Err(format!("expected {expected:?}, got end of expression")),
        }
    }

    /// Read a variable as an integer like dash's `lookupvarint`: unset or
    /// blank is 0, otherwise the value must be a whole C integer
    /// (`shell_integer_value`) or the expansion fails with
    /// `Illegal number`. Skipped (0) on a branch that is not evaluated.
    fn get_var(&self, name: &str) -> Result<i64, String> {
        if self.noeval {
            return Ok(0);
        }
        // Fast path: check integer cache first (avoids string→int parse)
        if let Some(n) = self.vars.get_int(name) {
            return Ok(n);
        }
        // Slow path: special params ($?, $$, $#) and non-cached vars
        let Some(value) = self
            .vars
            .get_special(name, self.exit_status, self.shell_pid, "", None)
            .or_else(|| self.vars.get(name).map(String::from))
        else {
            return Ok(0);
        };
        shell_integer_value(&value).ok_or_else(|| format!("Illegal number: {value}"))
    }

    fn set_var(&mut self, name: &str, value: i64) {
        if !self.noeval {
            // Use set_int to avoid i64→String→parse roundtrip
            let _ = self.vars.set_int(name, value);
        }
    }

    // ── Precedence climbing ──────────────────────────────────────

    fn parse_expr(&mut self) -> Result<i64, String> {
        self.parse_assignment()
    }

    fn parse_assignment(&mut self) -> Result<i64, String> {
        // Check for var = expr, var += expr, etc.
        if let Some(ArithToken::Var(name)) = self.peek().cloned() {
            let saved_pos = self.pos;
            self.pos += 1;

            if let Some(op) = self.peek().cloned() {
                match op {
                    ArithToken::Assign => {
                        self.pos += 1;
                        let val = self.parse_assignment()?;
                        self.set_var(&name, val);
                        return Ok(val);
                    }
                    ArithToken::AddAssign
                    | ArithToken::SubAssign
                    | ArithToken::MulAssign
                    | ArithToken::DivAssign
                    | ArithToken::ModAssign
                    | ArithToken::ShlAssign
                    | ArithToken::ShrAssign
                    | ArithToken::AndAssign
                    | ArithToken::OrAssign
                    | ArithToken::XorAssign => {
                        self.pos += 1;
                        let right = self.parse_assignment()?;
                        let binop = match op {
                            ArithToken::AddAssign => ArithToken::Plus,
                            ArithToken::SubAssign => ArithToken::Minus,
                            ArithToken::MulAssign => ArithToken::Star,
                            ArithToken::DivAssign => ArithToken::Slash,
                            ArithToken::ModAssign => ArithToken::Percent,
                            ArithToken::ShlAssign => ArithToken::Shl,
                            ArithToken::ShrAssign => ArithToken::Shr,
                            ArithToken::AndAssign => ArithToken::BitAnd,
                            ArithToken::OrAssign => ArithToken::BitOr,
                            _ => ArithToken::BitXor,
                        };
                        let val =
                            Self::apply_binop(&binop, self.get_var(&name)?, right, self.noeval)?
                                .expect("compound assignments map to binary operators");
                        self.set_var(&name, val);
                        return Ok(val);
                    }
                    _ => {}
                }
            }
            // Not an assignment — backtrack
            self.pos = saved_pos;
        }
        self.parse_ternary()
    }

    fn parse_ternary(&mut self) -> Result<i64, String> {
        let cond = self.parse_or()?;
        if self.peek() == Some(&ArithToken::Question) {
            self.pos += 1;
            // Short-circuit: only evaluate the taken branch (dash: noeval | !a / noeval | !!a)
            let saved = self.noeval;
            self.noeval = saved || cond == 0; // noeval then-branch if cond is false
            let then_val = self.parse_expr()?;
            self.expect(&ArithToken::Colon)?;
            self.noeval = saved || cond != 0; // noeval else-branch if cond is true
            let else_val = self.parse_expr()?;
            self.noeval = saved;
            Ok(if cond != 0 { then_val } else { else_val })
        } else {
            Ok(cond)
        }
    }

    fn parse_or(&mut self) -> Result<i64, String> {
        let mut left = self.parse_and()?;
        while self.peek() == Some(&ArithToken::Or) {
            self.pos += 1;
            // Short-circuit: if left is true, don't evaluate right side effects
            let saved = self.noeval;
            self.noeval = saved || left != 0;
            let right = self.parse_and()?;
            self.noeval = saved;
            left = if left != 0 || right != 0 { 1 } else { 0 };
        }
        Ok(left)
    }

    fn parse_and(&mut self) -> Result<i64, String> {
        let mut left = self.parse_binop(1)?;
        while self.peek() == Some(&ArithToken::And) {
            self.pos += 1;
            // Short-circuit: if left is false, don't evaluate right side effects
            let saved = self.noeval;
            self.noeval = saved || left == 0;
            let right = self.parse_binop(1)?;
            self.noeval = saved;
            left = if left != 0 && right != 0 { 1 } else { 0 };
        }
        Ok(left)
    }

    /// Apply a binary operator token to two operands. Returns None if the
    /// token is not a binary operator at this precedence level.
    ///
    /// Like dash, results wrap around in two's complement and shift counts
    /// are taken modulo 64, so no operand makes the shell panic. Division by
    /// zero is an error only on a branch that is evaluated (`noeval` off).
    fn apply_binop(
        tok: &ArithToken,
        left: i64,
        right: i64,
        noeval: bool,
    ) -> Result<Option<i64>, String> {
        Ok(Some(match tok {
            ArithToken::BitOr => left | right,
            ArithToken::BitXor => left ^ right,
            ArithToken::BitAnd => left & right,
            ArithToken::Eq => {
                if left == right {
                    1
                } else {
                    0
                }
            }
            ArithToken::Ne => {
                if left != right {
                    1
                } else {
                    0
                }
            }
            ArithToken::Lt => {
                if left < right {
                    1
                } else {
                    0
                }
            }
            ArithToken::Le => {
                if left <= right {
                    1
                } else {
                    0
                }
            }
            ArithToken::Gt => {
                if left > right {
                    1
                } else {
                    0
                }
            }
            ArithToken::Ge => {
                if left >= right {
                    1
                } else {
                    0
                }
            }
            ArithToken::Shl => left.wrapping_shl(right as u32),
            ArithToken::Shr => left.wrapping_shr(right as u32),
            ArithToken::Plus => left.wrapping_add(right),
            ArithToken::Minus => left.wrapping_sub(right),
            ArithToken::Star => left.wrapping_mul(right),
            ArithToken::Slash | ArithToken::Percent if right == 0 => {
                if noeval {
                    0
                } else {
                    return Err("division by zero".into());
                }
            }
            ArithToken::Slash => left.wrapping_div(right),
            ArithToken::Percent => left.wrapping_rem(right),
            _ => return Ok(None),
        }))
    }

    /// Precedence level for binary operators (higher = tighter binding).
    fn precedence(tok: &ArithToken) -> Option<u8> {
        Some(match tok {
            ArithToken::BitOr => 1,
            ArithToken::BitXor => 2,
            ArithToken::BitAnd => 3,
            ArithToken::Eq | ArithToken::Ne => 4,
            ArithToken::Lt | ArithToken::Le | ArithToken::Gt | ArithToken::Ge => 5,
            ArithToken::Shl | ArithToken::Shr => 6,
            ArithToken::Plus | ArithToken::Minus => 7,
            ArithToken::Star | ArithToken::Slash | ArithToken::Percent => 8,
            _ => return None,
        })
    }

    /// Parse binary operators using precedence climbing.
    fn parse_binop(&mut self, min_prec: u8) -> Result<i64, String> {
        let mut left = self.parse_unary()?;
        while let Some(tok) = self.peek().cloned()
            && let Some(prec) = Self::precedence(&tok)
            && prec >= min_prec
        {
            self.pos += 1;
            let right = self.parse_binop(prec + 1)?;
            left = Self::apply_binop(&tok, left, right, self.noeval)?.unwrap();
        }
        Ok(left)
    }

    fn parse_unary(&mut self) -> Result<i64, String> {
        match self.peek() {
            Some(&ArithToken::Plus) => {
                self.pos += 1;
                self.parse_unary()
            }
            Some(&ArithToken::Minus) => {
                self.pos += 1;
                Ok(self.parse_unary()?.wrapping_neg())
            }
            Some(&ArithToken::Not) => {
                self.pos += 1;
                let val = self.parse_unary()?;
                Ok(if val == 0 { 1 } else { 0 })
            }
            Some(&ArithToken::BitNot) => {
                self.pos += 1;
                Ok(!self.parse_unary()?)
            }
            _ => self.parse_primary(),
        }
    }

    fn parse_primary(&mut self) -> Result<i64, String> {
        match self.advance().cloned() {
            Some(ArithToken::Num(n)) => Ok(n),
            Some(ArithToken::Var(name)) => self.get_var(&name),
            Some(ArithToken::LParen) => {
                let val = self.parse_expr()?;
                self.expect(&ArithToken::RParen)?;
                Ok(val)
            }
            Some(tok) => Err(format!("unexpected token: {tok:?}")),
            None => Err("unexpected end of expression".into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn eval(expr: &str) -> i64 {
        let mut vars = Variables::new();
        eval_arith(expr, &mut vars, ExitStatus::SUCCESS, 1).unwrap()
    }

    fn eval_with_vars(expr: &str, vars: &mut Variables) -> i64 {
        eval_arith(expr, vars, ExitStatus::SUCCESS, 1).unwrap()
    }

    #[test]
    fn basic_arithmetic() {
        assert_eq!(eval("1 + 2"), 3);
        assert_eq!(eval("10 - 3"), 7);
        assert_eq!(eval("4 * 5"), 20);
        assert_eq!(eval("15 / 3"), 5);
        assert_eq!(eval("17 % 5"), 2);
    }

    #[test]
    fn precedence() {
        assert_eq!(eval("2 + 3 * 4"), 14);
        assert_eq!(eval("(2 + 3) * 4"), 20);
        assert_eq!(eval("10 - 2 * 3"), 4);
    }

    #[test]
    fn unary() {
        assert_eq!(eval("-5"), -5);
        assert_eq!(eval("+5"), 5);
        assert_eq!(eval("!0"), 1);
        assert_eq!(eval("!1"), 0);
        assert_eq!(eval("~0"), -1);
    }

    #[test]
    fn comparison() {
        assert_eq!(eval("1 == 1"), 1);
        assert_eq!(eval("1 == 2"), 0);
        assert_eq!(eval("1 != 2"), 1);
        assert_eq!(eval("1 < 2"), 1);
        assert_eq!(eval("2 <= 2"), 1);
        assert_eq!(eval("3 > 2"), 1);
        assert_eq!(eval("2 >= 3"), 0);
    }

    #[test]
    fn logical() {
        assert_eq!(eval("1 && 1"), 1);
        assert_eq!(eval("1 && 0"), 0);
        assert_eq!(eval("0 || 1"), 1);
        assert_eq!(eval("0 || 0"), 0);
    }

    #[test]
    fn bitwise() {
        assert_eq!(eval("5 & 3"), 1);
        assert_eq!(eval("5 | 3"), 7);
        assert_eq!(eval("5 ^ 3"), 6);
        assert_eq!(eval("1 << 3"), 8);
        assert_eq!(eval("16 >> 2"), 4);
    }

    #[test]
    fn ternary() {
        assert_eq!(eval("1 ? 10 : 20"), 10);
        assert_eq!(eval("0 ? 10 : 20"), 20);
    }

    #[test]
    fn variables() {
        let mut vars = Variables::new();
        vars.set("x", "10").unwrap();
        assert_eq!(eval_with_vars("x + 5", &mut vars), 15);
    }

    #[test]
    fn assignment() {
        let mut vars = Variables::new();
        assert_eq!(eval_with_vars("x = 42", &mut vars), 42);
        assert_eq!(vars.get("x"), Some("42"));
    }

    #[test]
    fn compound_assignment() {
        let mut vars = Variables::new();
        vars.set("x", "10").unwrap();
        assert_eq!(eval_with_vars("x += 5", &mut vars), 15);
        assert_eq!(vars.get("x"), Some("15"));
    }

    #[test]
    fn hex_octal() {
        assert_eq!(eval("0xff"), 255);
        assert_eq!(eval("0xFF"), 255);
        assert_eq!(eval("010"), 8);
        assert_eq!(eval("0x10"), 16);
    }

    #[test]
    fn division_by_zero() {
        let mut vars = Variables::new();
        assert!(eval_arith("1 / 0", &mut vars, ExitStatus::SUCCESS, 1).is_err());
        assert!(eval_arith("1 % 0", &mut vars, ExitStatus::SUCCESS, 1).is_err());
    }

    #[test]
    fn nested_parens() {
        assert_eq!(eval("((1 + 2) * (3 + 4))"), 21);
    }

    #[test]
    fn complex_expr() {
        assert_eq!(eval("2 + 3 * 4 - 1"), 13);
        assert_eq!(eval("(1 + 2) * 3 == 9"), 1);
        assert_eq!(eval("10 > 5 && 3 < 7"), 1);
    }
}
