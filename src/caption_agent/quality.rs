//! Deterministic checks on the current text. Findings are review prompts because
//! cross-language changes in word order and notation can be legitimate.
use std::collections::{BTreeMap, HashSet};

use super::{Quantity, ReviewIssue, SrtCue, quantities, same_quantities};

const NUMBER: &str = "Recognised numeric values or magnitudes differ from this source cue. Check the values and adjacent cues.";
const CURRENCY: &str =
    "The recognised currency attached to an amount changed. Check the currency against the source.";
const OWNER: &str = "The association or order of amounts changed. Check which speaker, entity or period owns each value.";
const POLARITY: &str = "The source and translation appear to reverse an explicit action negation. Verify whether the action happened.";
const LANGUAGE: &str = "The draft still reads as a source-language sentence without the requested target script. Check the translation.";

pub(crate) fn append_translation_checks(
    issues: &mut Vec<ReviewIssue>,
    source: &[SrtCue],
    draft: &[SrtCue],
    language: &str,
) {
    let mut checks = translation_issues(source, draft, language);
    let reported: HashSet<_> = issues.iter().collect();
    checks.retain(|check| !reported.contains(check));
    issues.extend(checks);
}

pub(crate) fn translation_issues(
    source: &[SrtCue],
    draft: &[SrtCue],
    language: &str,
) -> Vec<ReviewIssue> {
    let mut issues = Vec::new();
    for (source, draft) in source.iter().zip(draft) {
        let mut warn = |kind: &str, message: &str| {
            issues.push(ReviewIssue {
                cue_id: source.index,
                kind: kind.to_owned(),
                message: message.to_owned(),
            })
        };
        let source_amounts = quantities(&source.text);
        let draft_amounts = quantities(&draft.text);
        if !same_quantities(&source_amounts, &draft_amounts) {
            warn("number_mismatch", NUMBER);
        } else {
            if currencies_differ(&source_amounts, &draft_amounts, language) {
                warn("number_mismatch", CURRENCY);
            }
            if source_amounts.len() >= 2 {
                let before = named_amounts(&source.text, &source_amounts);
                let after = named_amounts(&draft.text, &draft_amounts);
                let changed = if !before.is_empty() && before.keys().eq(after.keys()) {
                    before
                        .iter()
                        .any(|(name, value)| !value.same_value(after[name]))
                } else {
                    !source_amounts
                        .iter()
                        .zip(&draft_amounts)
                        .all(|(a, b)| a.same_value(b))
                };
                if changed {
                    warn("meaning_alignment", OWNER);
                }
            }
        }
        if reversed_action(&source.text, &draft.text) || reversed_action(&draft.text, &source.text)
        {
            warn("meaning_alignment", POLARITY);
        }
        if untranslated_sentence(&source.text, &draft.text, language) {
            warn("meaning_alignment", LANGUAGE);
        }
    }
    issues
}

pub(super) fn unsafe_fact_change(source: &str, draft: &str) -> bool {
    if source == draft {
        return false;
    }
    let before = quantities(source);
    let after = quantities(draft);
    before.len() != after.len()
        || before
            .iter()
            .zip(&after)
            .any(|(a, b)| !a.same_value(b) || !currency_matches(a.currency, b.currency, "en"))
        || reordered_names(source, draft)
        || negations(source) != negations(draft)
}

// Use stable, unique Latin names/labels only when each has one amount. Other
// orders are flagged as ambiguous rather than guessing at translated names.
fn named_amounts<'a>(
    text: &'a str,
    values: &'a [super::Quantity],
) -> BTreeMap<&'a str, &'a super::Quantity> {
    let names = names_in_order(text);
    if names.len() != values.len() {
        return BTreeMap::new();
    }
    let named: BTreeMap<_, _> = names.into_iter().zip(values).collect();
    if named.len() == values.len() {
        named
    } else {
        BTreeMap::new()
    }
}

fn names_in_order(text: &str) -> Vec<&str> {
    text.split(|c: char| !c.is_ascii_alphabetic())
        .filter(|word| {
            word.as_bytes().first().is_some_and(u8::is_ascii_uppercase)
                && !matches!(
                    *word,
                    "The" | "We" | "They" | "It" | "In" | "On" | "For" | "And" | "At" | "Of" | "To"
                )
        })
        .collect()
}

fn reordered_names(source: &str, draft: &str) -> bool {
    let mut before = names_in_order(source);
    let mut after = names_in_order(draft);
    if before.len() < 2 || before.len() != after.len() || before == after {
        return false;
    }
    before.sort_unstable();
    after.sort_unstable();
    before == after
}

fn negations(text: &str) -> usize {
    let text = text.to_lowercase().replace('’', "'");
    let english = text
        .split(|c: char| !c.is_ascii_alphabetic() && c != '\'')
        .filter(|word| {
            matches!(
                *word,
                "not" | "no" | "never" | "cannot" | "without" | "neither" | "nor"
            ) || word.ends_with("n't")
        })
        .count();
    english
        + text
            .chars()
            .filter(|c| matches!(c, '不' | '没' | '沒' | '未' | '无' | '無' | '非'))
            .count()
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Currency {
    Dollar,
    Usd,
    Aud,
    Cad,
    Euro,
    Pound,
    Yuan,
    Yen,
}

pub(super) fn currency_at(chars: &[char], start: usize, end: usize) -> Option<Currency> {
    use Currency::*;
    // Look only immediately beside the number. Prefer qualified dollars over '$'.
    let left: String = chars[start.saturating_sub(12)..start].iter().collect();
    let right: String = chars[end..chars.len().min(end + 22)].iter().collect();
    let left = left.trim_end();
    let right = right.trim_start();
    for (currency, prefixes, suffixes) in [
        (
            Aud,
            &["au$", "a$", "aud"][..],
            &["澳元", "澳币", "澳幣", "australian dollar", "aud"][..],
        ),
        (
            Cad,
            &["ca$", "c$", "cad"],
            &["加元", "加币", "加幣", "canadian dollar", "cad"],
        ),
        (
            Usd,
            &["us$", "usd"],
            &["美元", "美金", "us dollar", "u.s. dollar", "usd"],
        ),
        (Euro, &["€", "eur"], &["欧元", "歐元", "euro", "eur", "€"]),
        (Pound, &["£", "gbp"], &["英镑", "英鎊", "pound", "gbp", "£"]),
        (
            Yuan,
            &["cny", "rmb", "人民币", "人民幣"],
            &[
                "人民币",
                "人民幣",
                "元人民币",
                "元人民幣",
                "yuan",
                "cny",
                "rmb",
            ],
        ),
        (Yen, &["jpy"], &["日元", "日圆", "日圓", "円", "yen", "jpy"]),
        (Dollar, &["$"], &["dollar", "块钱", "塊錢", "$"]),
    ] {
        // A bare English "pound" can also be a unit of weight.
        if currency == Pound && right.starts_with("pound") && right.contains(" of ") {
            continue;
        }
        if prefixes.iter().any(|p| left.ends_with(p))
            || suffixes.iter().any(|s| right.starts_with(s))
        {
            return Some(currency);
        }
    }
    None
}

fn currencies_differ(source: &[Quantity], draft: &[Quantity], language: &str) -> bool {
    if !source
        .iter()
        .chain(draft)
        .any(|amount| amount.currency.is_some())
    {
        return false;
    }
    let mut remaining: Vec<_> = draft.iter().collect();
    for amount in source {
        let exact = remaining
            .iter()
            .position(|other| amount.same_value(other) && amount.currency == other.currency);
        let matched = exact.or_else(|| {
            remaining.iter().position(|other| {
                amount.same_value(other)
                    && currency_matches(amount.currency, other.currency, language)
            })
        });
        if let Some(position) = matched {
            remaining.swap_remove(position);
        } else {
            return true;
        }
    }
    false
}

fn currency_matches(a: Option<Currency>, b: Option<Currency>, language: &str) -> bool {
    use Currency::*;
    a == b
        || matches!(
            (a, b),
            (Some(Dollar), Some(Usd | Aud | Cad)) | (Some(Usd | Aud | Cad), Some(Dollar))
        )
        || (b.is_none()
            && !matches!(
                language.to_ascii_lowercase().split(['-', '_']).next(),
                Some("en" | "english" | "zh" | "chinese" | "中文" | "简体中文" | "繁體中文")
            ))
}

// Compare only matching action verbs in single, declarative English/Chinese
// clauses. Antonyms can express a negative proposition using positive grammar.
fn reversed_action(english: &str, chinese: &str) -> bool {
    if !chinese
        .chars()
        .any(|c| matches!(c, '\u{3400}'..='\u{9fff}'))
    {
        return false;
    }
    let english = english
        .to_lowercase()
        .replace('’', "'")
        .replace("n't", " not");
    let words: Vec<_> = english
        .split(|c: char| !c.is_ascii_alphabetic())
        .filter(|w| !w.is_empty())
        .collect();
    if words.iter().any(|w| {
        matches!(
            *w,
            "if" | "unless"
                | "whether"
                | "but"
                | "and"
                | "only"
                | "until"
                | "without"
                | "never"
                | "neither"
                | "no"
        )
    }) || english.contains(['?', ';', ','])
        || chinese.contains(['？', '；', '，', '但', '若'])
    {
        return false;
    }
    for (forms, equivalents) in [
        (&["approve", "approved"][..], &["批准", "核准"][..]),
        (&["agree", "agreed"], &["同意", "赞成", "贊成"]),
        (&["accept", "accepted"], &["接受"]),
        (&["attend", "attended"], &["出席", "参加", "參加"]),
        (&["pay", "paid"], &["支付", "付款"]),
        (&["sign", "signed"], &["签署", "簽署"]),
    ] {
        let Some(verb) = words.iter().position(|w| forms.contains(w)) else {
            continue;
        };
        let direct_negative = verb.checked_sub(1).is_some_and(|i| words[i] == "not");
        let direct_positive = verb > 0
            && forms.last() == words.get(verb)
            && !words.contains(&"not")
            && words
                .iter()
                .any(|w| matches!(*w, "i" | "we" | "you" | "he" | "she" | "they"));
        for predicate in equivalents {
            let Some((before, after)) = chinese.split_once(predicate) else {
                continue;
            };
            let chinese_negative = [
                "不", "没", "沒", "未", "没有", "沒有", "不予", "未曾", "未能",
            ]
            .iter()
            .any(|marker| before.ends_with(marker));
            let chinese_positive = negations(chinese) == 0
                && !chinese.contains(['否', '拒', '反', '免', '待', '需', '须', '須'])
                && (after.starts_with('了')
                    || [
                        "我", "我们", "我們", "你", "他", "她", "他们", "他們", "已", "已经",
                        "已經",
                    ]
                    .iter()
                    .any(|subject| before.ends_with(subject)));
            if direct_negative && chinese_positive || direct_positive && chinese_negative {
                return true;
            }
        }
    }
    false
}

fn untranslated_sentence(source: &str, draft: &str, language: &str) -> bool {
    let lang = language.to_ascii_lowercase();
    let english_sentence = |text: &str| {
        if !text
            .chars()
            .filter(|c| c.is_alphabetic())
            .all(|c| c.is_ascii_alphabetic())
        {
            return false;
        }
        let words: Vec<_> = text
            .split(|c: char| !c.is_ascii_alphabetic())
            .filter(|w| !w.is_empty())
            .map(str::to_ascii_lowercase)
            .collect();
        matches!(
            words.join(" ").as_str(),
            "yes" | "no" | "thank you" | "hello world"
        ) || (words.len() >= 3
            && words.iter().any(|w| {
                matches!(
                    w.as_str(),
                    "i" | "we"
                        | "they"
                        | "she"
                        | "he"
                        | "it"
                        | "you"
                        | "is"
                        | "are"
                        | "was"
                        | "were"
                        | "did"
                        | "have"
                        | "has"
                        | "will"
                        | "should"
                )
            }))
    };
    match lang.split(['-', '_']).next().unwrap_or_default() {
        "zh"
        | "chinese"
        | "simplified chinese"
        | "traditional chinese"
        | "中文"
        | "简体中文"
        | "繁體中文"
        | "ja"
        | "japanese"
        | "ko"
        | "korean"
        | "ru"
        | "russian"
        | "ar"
        | "arabic" => english_sentence(source) && english_sentence(draft),
        "en" | "english" => {
            let chinese_sentence = |text: &str| {
                text.chars()
                    .filter(|c| matches!(c, '\u{3400}'..='\u{9fff}'))
                    .count()
                    >= 5
                    && text.contains(['我', '你', '他', '她', '们', '們', '了', '的', '是'])
                    && !text.chars().any(|c| c.is_ascii_alphabetic())
            };
            chinese_sentence(source) && chinese_sentence(draft)
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn findings(source: &str, draft: &str) -> Vec<ReviewIssue> {
        let cue = |text: &str| SrtCue {
            index: 7,
            start_ms: 0,
            end_ms: 2_000,
            text: text.into(),
        };
        translation_issues(&[cue(source)], &[cue(draft)], "zh-Hans")
    }

    #[test]
    fn source_cleanup_protects_short_negations_and_amounts_with_owners() {
        for (source, edit) in [
            ("We did not approve it.", "We did approve it."),
            ("She can’t attend.", "She can attend."),
            ("他们不批准。", "他们批准。"),
            ("It costs $20.", "It costs €20."),
            ("Ada 15 and Mo 25.", "Ada 25 and Mo 15."),
            ("Ada 15 and Mo 25.", "Mo 15 and Ada 25."),
            ("Ada paid Mo $20.", "Mo paid Ada $20."),
        ] {
            assert!(unsafe_fact_change(source, edit), "{source} -> {edit}");
        }
        assert!(!unsafe_fact_change("it wasn't $20", "It wasn’t $20."));
    }

    #[test]
    fn bilingual_checks_distinguish_currency_owner_and_language_errors_from_valid_translations() {
        for (source, draft, expected) in [
            ("It costs $20.", "费用为20欧元。", CURRENCY),
            ("Pay USD 20.", "付20澳元。", CURRENCY),
            ("Ada has 15 and Mo has 25.", "Ada 有25，Mo 有15。", OWNER),
            ("Ada has 15 and Mo has 25.", "Mo 有15，Ada 有25。", OWNER),
            ("We did not approve it.", "We did not approve it.", LANGUAGE),
            ("We did not approve it.", "It was rejected.", LANGUAGE),
            ("We did not approve it.", "我们批准了。", POLARITY),
            ("We approved it.", "我们没有批准。", POLARITY),
            ("Pay $20.", "付200美元。", NUMBER),
        ] {
            assert!(
                findings(source, draft)
                    .iter()
                    .any(|i| i.message == expected),
                "{source} -> {draft}"
            );
        }
        for (source, draft) in [
            ("Ada has 15 and Mo has 25.", "Mo 有25，Ada 有15。"),
            ("It costs $20 trillion.", "这要20万亿美元。"),
            ("They support one another.", "他们互相支持。"),
            ("No one came.", "没有人来。"),
            ("A little harder.", "难了一点。"),
            ("20 pounds of flour", "20磅面粉"),
            ("It wasn't bad.", "挺好的。"),
            ("We didn't approve it.", "我们拒绝了。"),
            ("We didn't approve it.", "我们没有批准。"),
            ("We did not only approve it.", "我们批准了。"),
            ("We refused to sign.", "我们没有签署。"),
            ("OpenAI Model X", "OpenAI Model X"),
        ] {
            assert!(findings(source, draft).is_empty(), "{source} -> {draft}");
        }
    }
}
