//! ISF pass `WIDTH`/`HEIGHT` expressions.

/// Evaluate an ISF pass `WIDTH`/`HEIGHT` expression against the render size.
///
/// The grammar is what the corpus actually uses and nothing more: numbers,
/// `$WIDTH` / `$HEIGHT`, `$someInput` (looked up as a parameter), the four
/// arithmetic operators, parentheses, and `floor` / `min` / `max`. Anything
/// else returns `None`, and the target falls back to the render size.
pub(crate) fn eval_size_expr(
    expr: &str,
    size: [u32; 2],
    lookup: &dyn Fn(&str) -> Option<f32>,
) -> Option<f32> {
    let mut ev = SizeExpr {
        b: expr.as_bytes(),
        i: 0,
        size,
        lookup,
    };
    let v = ev.expr()?;
    ev.space();
    (ev.i == ev.b.len() && v.is_finite()).then_some(v)
}

struct SizeExpr<'a> {
    b: &'a [u8],
    i: usize,
    size: [u32; 2],
    lookup: &'a dyn Fn(&str) -> Option<f32>,
}

impl<'a> SizeExpr<'a> {
    fn space(&mut self) {
        while self.b.get(self.i).is_some_and(|c| c.is_ascii_whitespace()) {
            self.i += 1;
        }
    }
    fn eat(&mut self, c: u8) -> bool {
        self.space();
        let hit = self.b.get(self.i) == Some(&c);
        self.i += usize::from(hit);
        hit
    }
    fn expr(&mut self) -> Option<f32> {
        let mut v = self.term()?;
        loop {
            if self.eat(b'+') {
                v += self.term()?;
            } else if self.eat(b'-') {
                v -= self.term()?;
            } else {
                return Some(v);
            }
        }
    }
    fn term(&mut self) -> Option<f32> {
        let mut v = self.unary()?;
        loop {
            if self.eat(b'*') {
                v *= self.unary()?;
            } else if self.eat(b'/') {
                v /= self.unary()?;
            } else {
                return Some(v);
            }
        }
    }
    fn unary(&mut self) -> Option<f32> {
        if self.eat(b'-') {
            return Some(-self.unary()?);
        }
        self.primary()
    }
    fn primary(&mut self) -> Option<f32> {
        self.space();
        if self.eat(b'(') {
            let v = self.expr()?;
            return self.eat(b')').then_some(v);
        }
        match self.b.get(self.i)? {
            b'$' => {
                self.i += 1;
                let name = self.ident();
                match name {
                    "WIDTH" => Some(self.size[0] as f32),
                    "HEIGHT" => Some(self.size[1] as f32),
                    _ => (self.lookup)(name),
                }
            }
            c if c.is_ascii_digit() || *c == b'.' => {
                let start = self.i;
                while self
                    .b
                    .get(self.i)
                    .is_some_and(|c| c.is_ascii_digit() || *c == b'.')
                {
                    self.i += 1;
                }
                std::str::from_utf8(&self.b[start..self.i])
                    .ok()?
                    .parse()
                    .ok()
            }
            _ => {
                let name = self.ident();
                if name.is_empty() || !self.eat(b'(') {
                    return None;
                }
                let a = self.expr()?;
                let b = self.eat(b',').then(|| self.expr()).flatten();
                if !self.eat(b')') {
                    return None;
                }
                match (name, b) {
                    ("floor", None) => Some(a.floor()),
                    ("ceil", None) => Some(a.ceil()),
                    ("min", Some(b)) => Some(a.min(b)),
                    ("max", Some(b)) => Some(a.max(b)),
                    _ => None,
                }
            }
        }
    }
    fn ident(&mut self) -> &'a str {
        let start = self.i;
        while self
            .b
            .get(self.i)
            .is_some_and(|c| c.is_ascii_alphanumeric() || *c == b'_')
        {
            self.i += 1;
        }
        std::str::from_utf8(&self.b[start..self.i]).unwrap_or("")
    }
}

#[cfg(test)]
mod tests {
    use super::eval_size_expr;

    fn ev(expr: &str) -> Option<f32> {
        eval_size_expr(expr, [1920, 1080], &|name| {
            (name == "buffQuality").then_some(0.5)
        })
    }

    #[test]
    fn the_forms_the_corpus_uses() {
        assert_eq!(ev("$WIDTH"), Some(1920.0));
        assert_eq!(ev("$HEIGHT/3.0"), Some(360.0));
        assert_eq!(ev("floor($WIDTH/4.0)"), Some(480.0));
        assert_eq!(ev("max(floor($HEIGHT*0.02),1.0)"), Some(21.0));
        assert_eq!(ev("floor($WIDTH*min((0.2),1.0))"), Some(384.0));
        assert_eq!(ev("$WIDTH / 100.0"), Some(19.2));
        assert_eq!(ev("64"), Some(64.0));
        assert_eq!(ev("floor($WIDTH*$buffQuality)"), Some(960.0));
    }

    #[test]
    fn anything_else_falls_back_to_the_render_size() {
        assert_eq!(ev("$WIDTH/"), None);
        assert_eq!(ev("clamp($WIDTH, 1.0, 2.0)"), None); // unsupported function
        assert_eq!(ev("$noSuchInput"), None);
        assert_eq!(ev("$WIDTH 4"), None); // trailing junk
        assert_eq!(ev("1.0/0.0"), None); // not finite
    }
}
