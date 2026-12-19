//! 後処理：置換ルールを上から順に適用する。

use regex::Regex;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ReplaceRule {
    pub from: String,
    pub to: String,
    #[serde(default)]
    pub regex: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum PostProcessError {
    #[error("置換ルール {index} の from が空です")]
    Empty { index: usize },
    #[error("置換ルール {index} の正規表現が正しくありません: {source}")]
    Regex {
        index: usize,
        #[source]
        source: regex::Error,
    },
}

enum Compiled {
    Plain(String, String),
    Regex(Regex, String),
}

#[derive(Default)]
pub struct PostProcessor {
    rules: Vec<Compiled>,
}

impl PostProcessor {
    pub fn new(rules: &[ReplaceRule]) -> Result<Self, PostProcessError> {
        let mut out = Vec::with_capacity(rules.len());
        for (i, r) in rules.iter().enumerate() {
            let index = i + 1;
            if r.from.is_empty() {
                return Err(PostProcessError::Empty { index });
            }
            out.push(if r.regex {
                let re = Regex::new(&r.from)
                    .map_err(|source| PostProcessError::Regex { index, source })?;
                Compiled::Regex(re, r.to.clone())
            } else {
                Compiled::Plain(r.from.clone(), r.to.clone())
            });
        }
        Ok(Self { rules: out })
    }

    pub fn apply(&self, text: &str) -> String {
        let mut s = text.to_string();
        for r in &self.rules {
            s = match r {
                Compiled::Plain(from, to) => s.replace(from.as_str(), to),
                Compiled::Regex(re, to) => re.replace_all(&s, to.as_str()).into_owned(),
            };
        }
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn applies_in_order() {
        let p = PostProcessor::new(&[
            ReplaceRule {
                from: "くろーど".into(),
                to: "Claude".into(),
                regex: false,
            },
            ReplaceRule {
                from: r"(\d+)円".into(),
                to: "¥$1".into(),
                regex: true,
            },
        ])
        .unwrap();
        assert_eq!(p.apply("くろーどは100円"), "Claudeは¥100");
    }

    #[test]
    fn rejects_bad_regex() {
        assert!(
            PostProcessor::new(&[ReplaceRule {
                from: "(".into(),
                to: "".into(),
                regex: true
            }])
            .is_err()
        );
    }
}
