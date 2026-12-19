//! 文字誤り率（CER）の計算。

use regex::Regex;
use std::sync::LazyLock;
use unicode_normalization::UnicodeNormalization;

/// strict：空白だけを除いて比較する
pub fn normalize_strict(s: &str) -> Vec<char> {
    s.chars().filter(|c| !c.is_whitespace()).collect()
}

static PUNCT_SYMBOL_SPACE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[\p{P}\p{S}\s]").expect("固定の正規表現"));

/// flex：NFKC で正規化し、句読点・記号・空白を除いて比較する
pub fn normalize_flex(s: &str) -> Vec<char> {
    let n: String = s.nfkc().collect();
    PUNCT_SYMBOL_SPACE.replace_all(&n, "").chars().collect()
}

/// 編集距離（置換・挿入・削除）
pub fn edit_distance(a: &[char], b: &[char]) -> usize {
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut cur = vec![0; b.len() + 1];
    for (i, ca) in a.iter().enumerate() {
        cur[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let sub = prev[j] + usize::from(ca != cb);
            cur[j + 1] = sub.min(prev[j + 1] + 1).min(cur[j] + 1);
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    prev[b.len()]
}

/// (編集距離, 正解の文字数)
pub fn cer_counts(reference: &[char], hypothesis: &[char]) -> (usize, usize) {
    (edit_distance(reference, hypothesis), reference.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distance() {
        let a: Vec<char> = "あいうえお".chars().collect();
        let b: Vec<char> = "あいえおか".chars().collect();
        assert_eq!(edit_distance(&a, &b), 2);
        assert_eq!(edit_distance(&a, &[]), 5);
    }

    #[test]
    fn flex_normalization() {
        assert_eq!(
            normalize_flex("Ｈ２Ａは、１回。"),
            "H2Aは1回".chars().collect::<Vec<_>>()
        );
        assert_eq!(normalize_strict("a b\tc"), vec!['a', 'b', 'c']);
    }
}
