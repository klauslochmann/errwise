//! The terminal dialogue of a curation session: one question at a time.
//!
//! The dialogue is a front end to the session file, nothing more. Every answer
//! is written to the file as soon as it is given, so quitting, a closed
//! terminal or a crash loses nothing: `errwise curate --resume` picks up from
//! the file. What an answer does is decided where it always is, when the
//! session is resumed; the dialogue only records it.
//!
//! Questions are asked in the order that wastes the least: those whose every
//! option has a fixed effect first, since they cost no model call, then those
//! that may have the rules rewritten — a rewrite replaces whatever is still
//! open. Within each group, the rules backed by the most reports come first.

use std::collections::BTreeMap;
use std::io::{BufRead, Write};

use anyhow::Result;

use super::session::{Effect, Question, Session};
use super::{standing_reports, ObservationRef, ProposedRule};

/// How a dialogue ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Outcome {
    pub answered: usize,
    pub skipped: usize,
    /// The user quit, or the input ended, before every question was asked.
    pub quit: bool,
}

const HELP: &str = "  a-d  pick that option\n  \
                    m    more evidence: every report the rule cites\n  \
                    s    skip: leave the question open\n  \
                    q    quit: answers so far are saved\n  \
                    any other text is your answer in your own words; the rules are rewritten \
                    with it\n";

/// The order questions are asked in, as indices into `session.questions`.
pub fn order(session: &Session, observations: &BTreeMap<String, ObservationRef>) -> Vec<usize> {
    let mut order: Vec<usize> = (0..session.questions.len())
        .filter(|&index| session.questions[index].answer.is_none())
        .collect();
    order.sort_by_key(|&index| {
        let question = &session.questions[index];
        let rewrites = question
            .options
            .iter()
            .any(|option| option.effect == Effect::Revise);
        let reports = rule_of(session, question).map_or(0, |rule| {
            standing_reports(&rule.observation_ids, observations)
        });
        (rewrites, std::cmp::Reverse(reports), index)
    });
    order
}

fn rule_of<'a>(session: &'a Session, question: &Question) -> Option<&'a ProposedRule> {
    let id = question.rule_id.as_deref()?;
    session.proposals.iter().find(|rule| rule.id == id)
}

/// Ask every open question, saving after each answer.
pub fn run(
    session: &mut Session,
    observations: &BTreeMap<String, ObservationRef>,
    input: &mut dyn BufRead,
    out: &mut dyn Write,
    save: &mut dyn FnMut(&Session) -> Result<()>,
) -> Result<Outcome> {
    let order = order(session, observations);
    let total = order.len();
    let mut outcome = Outcome::default();
    writeln!(
        out,
        "\n{total} question(s). Answer with the letter of an option, or in your own words; \
         `?` shows the keys."
    )?;
    for (position, &index) in order.iter().enumerate() {
        let question = session.questions[index].clone();
        show(
            out,
            session,
            &question,
            observations,
            position + 1,
            total,
            false,
        )?;
        let answer = loop {
            write!(out, "> ")?;
            out.flush()?;
            let mut line = String::new();
            if input.read_line(&mut line)? == 0 {
                writeln!(out)?;
                break None;
            }
            let line = line.trim();
            let lower = line.to_lowercase();
            if line.is_empty() {
                continue;
            }
            if let Some(option) = question
                .options
                .iter()
                .find(|option| option.key.eq_ignore_ascii_case(line))
            {
                break Some(Some(option.key.clone()));
            }
            match lower.as_str() {
                "s" => break Some(None),
                "q" => break None,
                "m" => {
                    show(
                        out,
                        session,
                        &question,
                        observations,
                        position + 1,
                        total,
                        true,
                    )?;
                }
                "?" | "h" => write!(out, "{HELP}")?,
                _ if line.chars().count() == 1 => {
                    writeln!(out, "  unknown key `{line}`; `?` shows the keys")?;
                }
                _ => break Some(Some(line.to_string())),
            }
        };
        match answer {
            // Quit, or the input ended.
            None => {
                outcome.quit = position < total;
                break;
            }
            Some(None) => outcome.skipped += 1,
            Some(Some(answer)) => {
                session.questions[index].answer = Some(answer);
                save(session)?;
                outcome.answered += 1;
            }
        }
    }
    writeln!(
        out,
        "\n{} answered, {} skipped{}.",
        outcome.answered,
        outcome.skipped,
        if outcome.quit { ", quit" } else { "" }
    )?;
    Ok(outcome)
}

/// One question, with the rule it is about and the evidence behind it.
fn show(
    out: &mut dyn Write,
    session: &Session,
    question: &Question,
    observations: &BTreeMap<String, ObservationRef>,
    position: usize,
    total: usize,
    all_evidence: bool,
) -> Result<()> {
    writeln!(
        out,
        "\n[{position}/{total}] {} · {:?} · asked by {}",
        question.id, question.kind, question.asked_by
    )?;
    if let Some(rule) = rule_of(session, question) {
        let cited: Vec<&ObservationRef> = rule
            .observation_ids
            .iter()
            .filter_map(|key| observations.get(key))
            .collect();
        let mut files: Vec<&str> = cited.iter().map(|o| o.path.as_str()).collect();
        files.sort_unstable();
        files.dedup();
        let refuted = cited.iter().filter(|o| o.refuted()).count();
        writeln!(
            out,
            "  rule {} ({})\n  \"{}\"",
            rule.id,
            match &rule.damage {
                Some(category) => format!("damage: {category}"),
                None => "no damage category".to_string(),
            },
            rule.statement.trim()
        )?;
        writeln!(
            out,
            "  evidence: {} report(s) · {} file(s){}",
            standing_reports(&rule.observation_ids, observations),
            files.len(),
            if refuted > 0 {
                format!(" · {refuted} refuted")
            } else {
                String::new()
            }
        )?;
        let shown = if all_evidence { cited.len() } else { 3 };
        for observation in cited.iter().take(shown) {
            writeln!(
                out,
                "    {}:{}  {}",
                observation.path,
                observation.line_start,
                one_line(&observation.quote, 70)
            )?;
            if all_evidence {
                writeln!(out, "      {}", one_line(&observation.note, 110))?;
            }
        }
        if cited.len() > shown {
            writeln!(out, "    … {} more (m)", cited.len() - shown)?;
        }
    }
    writeln!(out, "  {}", question.question)?;
    for option in &question.options {
        writeln!(
            out,
            "    {}) {}{}",
            option.key,
            option.label,
            if option.effect == Effect::Revise {
                "  [rewrites the rules]"
            } else {
                ""
            }
        )?;
    }
    Ok(())
}

/// Text on one line, cut to `max` characters.
fn one_line(text: &str, max: usize) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= max {
        return flat;
    }
    let cut: String = flat.chars().take(max.saturating_sub(1)).collect();
    format!("{cut}…")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::curate::session::{Inputs, QuestionKind, QuestionOption, KIND, VERSION};
    use crate::curate::Unmentioned;

    fn observation(key: &str) -> (String, ObservationRef) {
        (
            key.to_string(),
            ObservationRef {
                key: key.into(),
                source: "f".into(),
                pattern: String::new(),
                path: format!("src/{key}.rs"),
                line_start: 7,
                line_end: 7,
                quote: "let _ = remove_file(&tmp);".into(),
                note: "the error is dropped".into(),
                seen: 1,
                of: 1,
                refutation: None,
                damage: None,
                merged: vec![],
            },
        )
    }

    fn rule(id: &str, keys: &[&str]) -> ProposedRule {
        ProposedRule {
            id: id.into(),
            statement: format!("Rule {id}."),
            damage: Some("data_loss".into()),
            legacy_default: None,
            gym_labels: vec![],
            observation_ids: keys.iter().map(|key| key.to_string()).collect(),
            benign_twins: vec![],
            idiom_hints: vec![],
        }
    }

    fn question(id: &str, rule: &str, rewrites: bool) -> Question {
        Question {
            id: id.into(),
            rule_id: Some(rule.into()),
            kind: QuestionKind::Scope,
            asked_by: "errwise".into(),
            question: format!("Question {id}?"),
            options: vec![
                QuestionOption {
                    key: "a".into(),
                    label: "keep".into(),
                    effect: Effect::Accept,
                },
                QuestionOption {
                    key: "b".into(),
                    label: if rewrites { "narrow it" } else { "drop" }.into(),
                    effect: if rewrites {
                        Effect::Revise
                    } else {
                        Effect::Drop
                    },
                },
            ],
            answer: None,
        }
    }

    fn session() -> (Session, BTreeMap<String, ObservationRef>) {
        let observations: BTreeMap<_, _> = ["o1", "o2", "o3", "o4"]
            .into_iter()
            .map(observation)
            .collect();
        let session = Session {
            kind: KIND.into(),
            version: VERSION,
            inputs: Inputs {
                sources: vec![],
                rules: None,
                scope: "error-handling".into(),
                out: "o.yaml".into(),
                material_sha256: String::new(),
                rules_sha256: String::new(),
            },
            unmentioned: Unmentioned::Retire,
            proposals: vec![
                rule("small", &["o1"]),
                rule("large", &["o2", "o3", "o4"]),
                rule("rewritable", &["o1", "o2", "o3", "o4"]),
            ],
            decisions: vec![],
            questions: vec![
                question("q1", "small", false),
                question("q2", "rewritable", true),
                question("q3", "large", false),
            ],
        };
        (session, observations)
    }

    fn dialogue(
        session: &mut Session,
        observations: &BTreeMap<String, ObservationRef>,
        typed: &str,
    ) -> (Outcome, String, usize) {
        let mut input = std::io::Cursor::new(typed.as_bytes().to_vec());
        let mut out = Vec::new();
        let mut saves = 0;
        let outcome = run(session, observations, &mut input, &mut out, &mut |_| {
            saves += 1;
            Ok(())
        })
        .unwrap();
        (outcome, String::from_utf8(out).unwrap(), saves)
    }

    #[test]
    fn fixed_effects_come_first_and_more_evidence_first_within_them() {
        let (session, observations) = session();
        let ids: Vec<&str> = order(&session, &observations)
            .into_iter()
            .map(|index| session.questions[index].id.as_str())
            .collect();
        assert_eq!(ids, vec!["q3", "q1", "q2"]);
    }

    #[test]
    fn keys_own_words_skips_and_noise_are_told_apart() {
        let (mut session, observations) = session();
        // q3: noise, then help, then `b`; q1: skipped; q2: own words.
        let (outcome, out, saves) = dialogue(
            &mut session,
            &observations,
            "\nx\n?\nm\nB\ns\nonly outside tests\n",
        );
        assert_eq!(
            outcome,
            Outcome {
                answered: 2,
                skipped: 1,
                quit: false
            }
        );
        assert_eq!(saves, 2, "saved after every answer");
        let answers: Vec<Option<&str>> = session
            .questions
            .iter()
            .map(|question| question.answer.as_deref())
            .collect();
        assert_eq!(answers, vec![None, Some("only outside tests"), Some("b")]);
        assert!(out.contains("unknown key `x`"), "{out}");
        assert!(out.contains("pick that option"), "{out}");
        assert!(
            out.contains("the error is dropped"),
            "`m` shows the notes:\n{out}"
        );
        assert!(out.contains("[rewrites the rules]"), "{out}");
    }

    #[test]
    fn quitting_or_running_out_of_input_keeps_what_was_answered() {
        let (mut session, observations) = session();
        let (outcome, _, saves) = dialogue(&mut session, &observations, "a\nq\n");
        assert_eq!(outcome.answered, 1);
        assert!(outcome.quit);
        assert_eq!(saves, 1);

        let (mut session, observations) = self::session();
        let (outcome, _, _) = dialogue(&mut session, &observations, "a\n");
        assert_eq!(outcome.answered, 1);
        assert!(outcome.quit, "the input ended before every question");
    }
}
