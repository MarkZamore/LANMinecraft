use super::*;
use regex::Regex;
use std::{cmp::Ordering as Order, sync::LazyLock};

#[derive(Debug, Clone, Eq)]
pub(super) struct Version([u64; 8], usize, Option<String>);
impl Ord for Version {
    fn cmp(&self, b: &Self) -> Order {
        self.0.cmp(&b.0).then_with(|| match (&self.2, &b.2) {
            (None, None) => Order::Equal,
            (Some(_), None) => Order::Less,
            (None, Some(_)) => Order::Greater,
            (Some(a), Some(b)) => {
                let mut result = Order::Equal;
                for (x, y) in a.split('.').zip(b.split('.')) {
                    result = match (x.parse::<u64>(), y.parse::<u64>()) {
                        (Ok(x), Ok(y)) => x.cmp(&y),
                        (Ok(_), _) => Order::Less,
                        (_, Ok(_)) => Order::Greater,
                        _ => x.cmp(y),
                    };
                    if !result.is_eq() {
                        break;
                    }
                }
                result.then_with(|| a.split('.').count().cmp(&b.split('.').count()))
            }
        })
    }
}
impl PartialEq for Version {
    fn eq(&self, b: &Self) -> bool {
        self.cmp(b).is_eq()
    }
}
impl PartialOrd for Version {
    fn partial_cmp(&self, b: &Self) -> Option<Order> {
        Some(self.cmp(b))
    }
}
impl Version {
    pub(super) fn new(text: &str) -> Result<Self> {
        static PATTERN: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r"^([0-9]+(?:\.[0-9]+){0,7})(?:-([0-9A-Za-z.-]*))?(?:\+[0-9A-Za-z.-]+)?$")
                .unwrap()
        });
        ensure!(text.len() <= 256);
        let cap = PATTERN
            .captures(text.trim())
            .with_context(|| format!("Неверная версия {text}"))?;
        let mut a = [0; 8];
        let mut n = 0;
        for part in cap[1].split('.') {
            a[n] = part.parse()?;
            n += 1;
        }
        Ok(Self(a, n, cap.get(2).map(|s| s.as_str().to_owned())))
    }
    pub(super) fn major(&self) -> u64 {
        self.0[0]
    }
    pub(super) fn accepts(&self, range: &str) -> Result<bool> {
        ensure!(range.len() <= 4096);
        let mut matches = false;
        for (i, term) in range.split("||").map(str::trim).enumerate() {
            ensure!(i < 128 && !term.is_empty() && !term.ends_with(','));
            matches |= if term.starts_with(['[', '(']) {
                self.maven(term)?
            } else {
                self.comparison(term)?
            };
        }
        Ok(matches)
    }
    fn maven(&self, mut s: &str) -> Result<bool> {
        let mut matches = false;
        for _ in 0..128 {
            ensure!(s.starts_with(['[', '(']));
            let end = s.find([']', ')']).context("Нет границы диапазона")?;
            let lower = s.starts_with('[');
            let upper = s[..=end].ends_with(']');
            let body = &s[1..end];
            if let Some((l, r)) = body.split_once(',') {
                let lo = (!l.trim().is_empty()).then(|| Self::new(l)).transpose()?;
                let hi = (!r.trim().is_empty()).then(|| Self::new(r)).transpose()?;
                ensure!(
                    !(lower && lo.is_none() || upper && hi.is_none())
                        && lo.as_ref().zip(hi.as_ref()).is_none_or(|(a, b)| a <= b)
                );
                matches |= lo.as_ref().is_none_or(|v| self > v || lower && self == v)
                    && hi.as_ref().is_none_or(|v| self < v || upper && self == v);
            } else {
                ensure!(lower && upper);
                matches |= self == &Self::new(body)?;
            }
            s = s[end + 1..].trim_start();
            if s.is_empty() {
                return Ok(matches);
            }
            s = s
                .strip_prefix(',')
                .context("Неверная граница диапазона")?
                .trim_start();
        }
        bail!("Слишком много диапазонов")
    }
    fn comparison(&self, mut s: &str) -> Result<bool> {
        static TERM: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"^(>=|<=|>|<|=|~|\^)?\s*([^\s,]+)\s*(?:,\s*)?").unwrap());
        let mut accepted = true;
        for _ in 0..128 {
            let cap = TERM.captures(s).context("Неверное ограничение версии")?;
            let op = cap.get(1).map_or("", |s| s.as_str());
            let value = &cap[2];
            let parts: Vec<_> = value.split('.').collect();
            let wildcard = |s: &&str| matches!(*s, "*" | "x" | "X");
            if let Some(i) = parts.iter().position(wildcard) {
                ensure!(matches!(op, "" | "=") && parts[i..].iter().all(wildcard));
                if i != 0 {
                    let v = Self::new(&parts[..i].join("."))?;
                    accepted &= v.0[..i] == self.0[..i];
                }
            } else {
                let v = Self::new(value)?;
                accepted &= match op {
                    "=" | "" => self == &v,
                    ">=" => self >= &v,
                    "<=" => self <= &v,
                    ">" => self > &v,
                    "<" => self < &v,
                    "^" | "~" => {
                        let mut high = v.clone();
                        let idx = if op == "~" {
                            1.min(v.1 - 1)
                        } else {
                            v.0.iter().position(|n| *n > 0).unwrap_or(v.1 - 1)
                        };
                        high.0[idx] = high.0[idx]
                            .checked_add(1)
                            .context("Слишком большая версия")?;
                        high.0[idx + 1..].fill(0);
                        high.2 = Some(String::new());
                        self >= &v && self < &high
                    }
                    _ => bail!("Неизвестное ограничение"),
                }
            }
            s = &s[cap[0].len()..];
            if s.is_empty() {
                return Ok(accepted);
            }
        }
        bail!("Слишком много ограничений")
    }
}
