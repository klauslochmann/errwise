//! A curation session: the proposals of a curation and the questions it asks.
//!
//! A curation that has questions does not write a rule file. It writes a
//! session file holding what the model proposed, what was already decided, and
//! the open questions. The user answers in the file (`answer: b`, or a sentence
//! of their own) and runs `errwise curate --resume <session>`:
//!
//! - an answer that picks an option with a fixed effect (`accept`,
//!   `keep_damage`, `no_damage`, `drop`) is applied by the harness, with no
//!   model call;
//! - an answer in the user's own words, or an option whose effect is `revise`,
//!   reruns the final curation call with every decision in its prompt. The
//!   batch calls before it are cached, so only that call is paid again.
//!
//! When no question is left open, the candidate rule file is written as
//! before. The file is the interface, so a terminal dialogue later is a front
//! end to it, and a session can be answered anywhere and replayed anywhere.
//!
//! Two kinds of question are asked: the model's, about what the code cannot
//! settle, and the harness's own, about every rule that rests on a single
//! report — whether it is a practice or a one-off bug is the user's call.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

use super::{standing_reports, ApplyOptions, ObservationRef, ProposedRule, Unmentioned};

pub const KIND: &str = "errwise-curation-session";
pub const VERSION: u32 = 1;

/// How many questions of the model one round keeps.
pub const MAX_MODEL_QUESTIONS: usize = 8;

/// What the final curation call is told about asking, when someone answers.
pub const ASK_GUIDE: &str = "\
Questions: the user answers questions before the rules are written. Where the code does not \
settle a point — whether a pattern is intended, whether this project would ship the defect, how \
far a rule reaches, or which of two conflicting observations is right — ask in `questions` \
instead of guessing. Ask at most 8, only what matters for the rules, each about one submitted \
rule (`rule_id`) or about none, with two to four options. Give every option the effect it has on \
the rule: `accept` keeps it as submitted, `keep_damage` keeps its damage category so its findings \
block, `no_damage` removes the category so each finding is judged by its own damage, `drop` \
removes it, `revise` has it rewritten with the answer. A question about no single rule can only \
be acted on by rewriting, so its options are `accept` (leave the rules as they are) or `revise`. \
Never ask what the decisions of the user already settle.\n";

/// What the final call is told when nobody answers.
pub const NO_ASK_GUIDE: &str = "\
Questions: nobody answers questions in this run. Submit `questions` as an empty list.\n";

/// What an answer does to the rule it is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Effect {
    Accept,
    /// Keep the rule's damage category, even on a single report: its findings
    /// block. `blocking` in sessions written before errwise 0.9.
    #[serde(alias = "blocking")]
    KeepDamage,
    /// Remove the rule's damage category: each finding is judged by its own
    /// damage. `advisory` in sessions written before errwise 0.9.
    #[serde(alias = "advisory")]
    NoDamage,
    Drop,
    Revise,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuestionKind {
    Intent,
    Severity,
    Scope,
    Conflict,
}

/// A question as the model submits it.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProposedQuestion {
    pub rule_id: Option<String>,
    pub kind: QuestionKind,
    pub question: String,
    pub options: Vec<ProposedOption>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProposedOption {
    pub label: String,
    pub effect: Effect,
}

/// A question in the session file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Question {
    pub id: String,
    #[serde(default)]
    pub rule_id: Option<String>,
    pub kind: QuestionKind,
    /// `model` or `errwise`.
    pub asked_by: String,
    pub question: String,
    pub options: Vec<QuestionOption>,
    /// The key of an option, or the user's own words. Empty while open.
    #[serde(default)]
    pub answer: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QuestionOption {
    pub key: String,
    pub label: String,
    pub effect: Effect,
}

/// An answered question.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Decision {
    pub question_id: String,
    #[serde(default)]
    pub rule_id: Option<String>,
    pub question: String,
    pub answer: String,
    pub effect: Effect,
}

/// What a session was started from, so a resume can tell when it changed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Inputs {
    pub sources: Vec<PathBuf>,
    pub rules: Option<PathBuf>,
    pub scope: String,
    /// The candidate rule file the session ends in.
    pub out: PathBuf,
    pub material_sha256: String,
    pub rules_sha256: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Session {
    pub kind: String,
    pub version: u32,
    pub inputs: Inputs,
    pub unmentioned: Unmentioned,
    /// The rules as the model proposed them; decisions are applied on top.
    pub proposals: Vec<ProposedRule>,
    #[serde(default)]
    pub decisions: Vec<Decision>,
    #[serde(default)]
    pub questions: Vec<Question>,
}

impl Session {
    pub fn read(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("read session {}", path.display()))?;
        let session: Session = serde_yaml::from_str(&text)
            .with_context(|| format!("parse session {}", path.display()))?;
        if session.kind != KIND {
            bail!("{} is not a curation session", path.display());
        }
        if session.version != VERSION {
            bail!(
                "{} is a version {} session; this errwise reads version {VERSION}",
                path.display(),
                session.version
            );
        }
        Ok(session)
    }

    pub fn write(&self, path: &Path) -> Result<()> {
        let body = serde_yaml::to_string(self).context("render the session")?;
        let text = format!(
            "# A curation session. Answer each question by setting `answer:` to the key of an\n\
             # option (a, b, ...) or to your own words, then run:\n\
             #   errwise curate --resume {}\n\
             # Answers in your own words have the rules rewritten with them.\n{body}",
            path.display()
        );
        crate::atomic::write(path, text).with_context(|| format!("write {}", path.display()))
    }

    /// Move every answered question into `decisions`, and return the new ones.
    ///
    /// An answer that names an option, by key or by label, takes its effect;
    /// any other answer is the user's own words, and a revision.
    pub fn record_answers(&mut self) -> Vec<Decision> {
        let mut recorded = Vec::new();
        let mut open = Vec::new();
        for question in std::mem::take(&mut self.questions) {
            let Some(answer) = question
                .answer
                .as_deref()
                .map(str::trim)
                .filter(|answer| !answer.is_empty())
            else {
                open.push(question);
                continue;
            };
            let chosen = question.options.iter().find(|option| {
                option.key.eq_ignore_ascii_case(answer) || option.label.eq_ignore_ascii_case(answer)
            });
            let (answer, effect) = match chosen {
                Some(option) => (option.label.clone(), option.effect),
                None => (answer.to_string(), Effect::Revise),
            };
            recorded.push(Decision {
                question_id: question.id,
                rule_id: question.rule_id,
                question: question.question,
                answer,
                effect,
            });
        }
        self.questions = open;
        self.decisions.extend(recorded.iter().cloned());
        recorded
    }

    /// The number the next question gets.
    pub fn next_question_number(&self) -> usize {
        self.decisions
            .iter()
            .map(|decision| decision.question_id.as_str())
            .chain(self.questions.iter().map(|question| question.id.as_str()))
            .filter_map(|id| id.strip_prefix('q')?.parse::<usize>().ok())
            .max()
            .unwrap_or(0)
            + 1
    }
}

/// Apply the decisions with a fixed effect to the proposals.
///
/// A dropped rule is removed, and retired if the rule file had it; a rule whose
/// damage category the user kept keeps it even on a single report. Only the
/// last answer about a rule counts.
pub fn apply_decisions(
    mut proposals: Vec<ProposedRule>,
    decisions: &[Decision],
    unmentioned: Unmentioned,
) -> (Vec<ProposedRule>, ApplyOptions) {
    let mut options = ApplyOptions {
        unmentioned,
        ..ApplyOptions::default()
    };
    let mut last: BTreeMap<&str, Effect> = BTreeMap::new();
    for decision in decisions {
        if let Some(rule_id) = &decision.rule_id {
            last.insert(rule_id.as_str(), decision.effect);
        }
    }
    for (rule_id, effect) in last {
        match effect {
            Effect::Drop => {
                proposals.retain(|rule| rule.id != rule_id);
                options.retire.insert(rule_id.to_string());
            }
            Effect::KeepDamage => {
                options.confirmed_blocking.insert(rule_id.to_string());
            }
            Effect::NoDamage => {
                if let Some(rule) = proposals.iter_mut().find(|rule| rule.id == rule_id) {
                    rule.damage = None;
                }
            }
            Effect::Accept | Effect::Revise => {}
        }
    }
    (proposals, options)
}

/// The decisions, as the final call's prompt states them.
pub fn decisions_prompt(decisions: &[Decision]) -> String {
    if decisions.is_empty() {
        return String::new();
    }
    let mut out = String::from(
        "Decisions of the user. Follow them; a rule a decision names keeps its id. Do not ask \
         about them again.\n",
    );
    for decision in decisions {
        out.push_str(&format!(
            "- {}{} — answer: {}\n",
            decision
                .rule_id
                .as_deref()
                .map(|id| format!("[{id}] "))
                .unwrap_or_default(),
            decision.question.trim(),
            decision.answer.trim()
        ));
    }
    out
}

/// Give a question asked again the id it had before, so the user meets it
/// under the same name after a rewrite.
pub fn carry_ids(questions: &mut [Question], previous: &[Question]) {
    let mut taken: BTreeSet<String> = BTreeSet::new();
    for question in questions.iter_mut() {
        if let Some(old) = previous.iter().find(|old| {
            old.rule_id == question.rule_id
                && old.question == question.question
                && !taken.contains(&old.id)
        }) {
            question.id = old.id.clone();
            taken.insert(old.id.clone());
        }
    }
}

/// The questions of one round: the model's, checked, and the harness's own.
///
/// A model question is dropped when it is malformed — no text, fewer than two
/// or more than four options, a rule id that names no proposal — or repeats a
/// decided question; past [`MAX_MODEL_QUESTIONS`] the rest are dropped. Every
/// dropped question is returned as a warning. The harness then asks about each
/// rule that rests on a single report, unless a question or a decision already
/// covers that rule.
pub fn questions_for(
    model: Vec<ProposedQuestion>,
    proposals: &[ProposedRule],
    observations: &BTreeMap<String, ObservationRef>,
    decisions: &[Decision],
    first_number: usize,
) -> (Vec<Question>, Vec<String>) {
    let ids: BTreeSet<&str> = proposals.iter().map(|rule| rule.id.as_str()).collect();
    let decided_rules: BTreeSet<&str> = decisions
        .iter()
        .filter_map(|decision| decision.rule_id.as_deref())
        .collect();
    let decided_questions: BTreeSet<String> = decisions
        .iter()
        .map(|decision| decision.question.trim().to_lowercase())
        .collect();
    let mut questions: Vec<Question> = Vec::new();
    let mut warnings = Vec::new();
    let mut number = first_number;
    let keys = ["a", "b", "c", "d"];

    for proposed in model {
        let text = proposed.question.trim();
        let problem = if text.is_empty() {
            Some("it has no text".to_string())
        } else if !(2..=4).contains(&proposed.options.len()) {
            Some(format!("it has {} options", proposed.options.len()))
        } else if proposed
            .options
            .iter()
            .any(|option| option.label.trim().is_empty())
        {
            Some("an option has no label".to_string())
        } else if let Some(id) = proposed.rule_id.as_deref().filter(|id| !ids.contains(id)) {
            Some(format!("it names `{id}`, which is not a submitted rule"))
        } else if decided_questions.contains(&text.to_lowercase()) {
            Some("it was already answered".to_string())
        } else if questions.len() >= MAX_MODEL_QUESTIONS {
            Some(format!("only {MAX_MODEL_QUESTIONS} questions are asked"))
        } else {
            None
        };
        if let Some(problem) = problem {
            warnings.push(format!("question left out, {problem}: {text}"));
            continue;
        }
        // A fixed effect needs a rule to act on. Without one, the only way
        // to act on an answer is to rewrite the rules with it.
        let about_a_rule = proposed.rule_id.is_some();
        questions.push(Question {
            id: format!("q{number}"),
            rule_id: proposed.rule_id,
            kind: proposed.kind,
            asked_by: "model".into(),
            question: text.to_string(),
            options: proposed
                .options
                .into_iter()
                .zip(keys)
                .map(|(option, key)| QuestionOption {
                    key: key.into(),
                    label: option.label.trim().to_string(),
                    effect: match option.effect {
                        Effect::Accept => Effect::Accept,
                        _ if !about_a_rule => Effect::Revise,
                        effect => effect,
                    },
                })
                .collect(),
            answer: None,
        });
        number += 1;
    }

    for rule in proposals {
        let covered = decided_rules.contains(rule.id.as_str())
            || questions
                .iter()
                .any(|question| question.rule_id.as_deref() == Some(rule.id.as_str()));
        if covered || standing_reports(&rule.observation_ids, observations) >= 2 {
            continue;
        }
        questions.push(Question {
            id: format!("q{number}"),
            rule_id: Some(rule.id.clone()),
            kind: QuestionKind::Scope,
            asked_by: "errwise".into(),
            // The statement is in the session's proposals, and the dialogue
            // shows it above the question; the question need not repeat it.
            question: format!(
                "`{}` rests on a single report. Is it a practice for the whole project, or a \
                 one-off bug?",
                rule.id
            ),
            options: {
                let mut options = vec![(
                    "a practice; judge each finding by its own damage".to_string(),
                    Effect::NoDamage,
                )];
                if let Some(category) = &rule.damage {
                    options.push((
                        format!(
                            "a practice this project would not ship against: keep \
                             `{category}`, so its findings block"
                        ),
                        Effect::KeepDamage,
                    ));
                }
                options.push(("a one-off bug, drop the rule".to_string(), Effect::Drop));
                options
                    .into_iter()
                    .zip(["a", "b", "c"])
                    .map(|((label, effect), key)| QuestionOption {
                        key: key.into(),
                        label,
                        effect,
                    })
                    .collect()
            },
            answer: None,
        });
        number += 1;
    }
    (questions, warnings)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(id: &str, keys: &[&str], damage: Option<&str>) -> ProposedRule {
        ProposedRule {
            id: id.into(),
            statement: "A statement.".into(),
            damage: damage.map(str::to_string),
            legacy_default: None,
            gym_labels: vec![],
            observation_ids: keys.iter().map(|key| key.to_string()).collect(),
            benign_twins: vec![],
            idiom_hints: vec![],
        }
    }

    fn observations(keys: &[&str]) -> BTreeMap<String, ObservationRef> {
        keys.iter()
            .map(|key| {
                (
                    key.to_string(),
                    ObservationRef {
                        key: key.to_string(),
                        source: "f".into(),
                        pattern: String::new(),
                        path: "a.rs".into(),
                        line_start: 1,
                        line_end: 1,
                        quote: "q".into(),
                        note: "n".into(),
                        seen: 1,
                        of: 1,
                        refutation: None,
                        damage: None,
                        merged: vec![],
                    },
                )
            })
            .collect()
    }

    fn option(label: &str, effect: Effect) -> ProposedOption {
        ProposedOption {
            label: label.into(),
            effect,
        }
    }

    #[test]
    fn a_rule_on_a_single_report_gets_a_question_and_a_backed_one_does_not() {
        let proposals = vec![
            rule("single", &["f/1"], Some("hang")),
            rule("backed", &["f/2", "f/3"], Some("hang")),
        ];
        let (questions, warnings) = questions_for(
            vec![],
            &proposals,
            &observations(&["f/1", "f/2", "f/3"]),
            &[],
            1,
        );
        assert!(warnings.is_empty());
        assert_eq!(questions.len(), 1);
        assert_eq!(questions[0].id, "q1");
        assert_eq!(questions[0].rule_id.as_deref(), Some("single"));
        assert_eq!(questions[0].asked_by, "errwise");
    }

    #[test]
    fn malformed_model_questions_are_left_out_with_a_warning() {
        let proposals = vec![rule("backed", &["f/1", "f/2"], Some("hang"))];
        let good = ProposedQuestion {
            rule_id: Some("backed".into()),
            kind: QuestionKind::Intent,
            question: "Is cleanup an exception?".into(),
            options: vec![option("yes", Effect::Revise), option("no", Effect::Accept)],
        };
        let unknown_rule = ProposedQuestion {
            rule_id: Some("nope".into()),
            ..good.clone()
        };
        let one_option = ProposedQuestion {
            options: vec![option("yes", Effect::Accept)],
            ..good.clone()
        };
        let (questions, warnings) = questions_for(
            vec![good, unknown_rule, one_option],
            &proposals,
            &observations(&["f/1", "f/2"]),
            &[],
            4,
        );
        assert_eq!(questions.len(), 1);
        assert_eq!(questions[0].id, "q4");
        assert_eq!(questions[0].options[1].key, "b");
        assert_eq!(warnings.len(), 2, "{warnings:?}");
    }

    #[test]
    fn a_question_about_no_rule_can_only_accept_or_revise() {
        let question = ProposedQuestion {
            rule_id: None,
            kind: QuestionKind::Scope,
            question: "Do the rules cover tests?".into(),
            options: vec![
                option("yes", Effect::Accept),
                option("no, drop the test rules", Effect::Drop),
                option("only without a category", Effect::NoDamage),
            ],
        };
        let (questions, _) = questions_for(vec![question], &[], &BTreeMap::new(), &[], 1);
        let effects: Vec<Effect> = questions[0]
            .options
            .iter()
            .map(|option| option.effect)
            .collect();
        assert_eq!(
            effects,
            vec![Effect::Accept, Effect::Revise, Effect::Revise]
        );
    }

    #[test]
    fn answers_by_key_label_or_own_words_become_decisions() {
        let question = |id: &str, answer: Option<&str>| Question {
            id: id.into(),
            rule_id: Some("r".into()),
            kind: QuestionKind::Scope,
            asked_by: "errwise".into(),
            question: format!("question {id}"),
            options: vec![
                QuestionOption {
                    key: "a".into(),
                    label: "keep".into(),
                    effect: Effect::Accept,
                },
                QuestionOption {
                    key: "b".into(),
                    label: "drop it".into(),
                    effect: Effect::Drop,
                },
            ],
            answer: answer.map(str::to_string),
        };
        let mut session = Session {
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
            proposals: vec![],
            decisions: vec![],
            questions: vec![
                question("q1", Some(" B ")),
                question("q2", Some("Drop it")),
                question("q3", Some("only in tests")),
                question("q4", None),
                question("q5", Some("  ")),
            ],
        };
        let recorded = session.record_answers();
        let effects: Vec<Effect> = recorded.iter().map(|decision| decision.effect).collect();
        assert_eq!(effects, vec![Effect::Drop, Effect::Drop, Effect::Revise]);
        assert_eq!(recorded[2].answer, "only in tests");
        let open: Vec<&str> = session.questions.iter().map(|q| q.id.as_str()).collect();
        assert_eq!(open, vec!["q4", "q5"]);
        assert_eq!(session.next_question_number(), 6);
    }

    #[test]
    fn decisions_drop_and_set_the_damage_and_the_last_one_wins() {
        let decision = |rule: &str, effect: Effect| Decision {
            question_id: "q".into(),
            rule_id: Some(rule.into()),
            question: "?".into(),
            answer: "!".into(),
            effect,
        };
        let proposals = vec![
            rule("gone", &["f/1"], Some("hang")),
            rule("hard", &["f/2"], Some("crash")),
            rule("soft", &["f/3"], Some("hang")),
        ];
        let (proposals, options) = apply_decisions(
            proposals,
            &[
                decision("gone", Effect::Drop),
                decision("hard", Effect::NoDamage),
                decision("hard", Effect::KeepDamage),
                decision("soft", Effect::NoDamage),
            ],
            Unmentioned::Keep,
        );
        let ids: Vec<&str> = proposals.iter().map(|rule| rule.id.as_str()).collect();
        assert_eq!(ids, vec!["hard", "soft"]);
        // Only the last answer counts: `hard` keeps its category…
        assert_eq!(proposals[0].damage.as_deref(), Some("crash"));
        assert!(options.confirmed_blocking.contains("hard"));
        // …and `soft` loses its own.
        assert_eq!(proposals[1].damage, None);
        assert!(!options.confirmed_blocking.contains("soft"));
        assert!(options.confirmed_blocking.contains("hard"));
        assert!(options.retire.contains("gone"));
        assert_eq!(options.unmentioned, Unmentioned::Keep);
    }
}
