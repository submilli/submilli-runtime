//! `submilli:human` — ask a person a question and wait for the answer.
//!
//! `ask` puts one question, answered with text or by picking from choices, to the
//! person the run acts for (`to: "human"`) or to an administrator (`to: "admin"`),
//! through the embedder's [`AskProvider::ask`](crate::runtime::AskProvider::ask), a hook
//! of its own beside approvals. The wait is one durable effect, [`QUESTION_OPERATION`],
//! run like an approval's: a replay returns the recorded outcome without asking again,
//! and waiting is not running time
//! ([`StoreData::clock_paused`]). No answer throws a catchable `NoAnswerError`.
//!
//! A `sensitive` question asks for a credential, such as a sign-in code. Only a
//! package may ask one, as only a package may read a secret, so the value cannot
//! reach the program a model writes; and its answer never reaches the call log.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use serde::Deserialize;
use wasmtime::{FuncType, HeapType, Linker, RefType, Val, ValType};

use crate::runtime::StoreData;
use crate::runtime::approvals::Approver;
use crate::runtime::asks::{
    AnswerSpec, AnswerValue, AskError, Choice, DismissConditionSpec, MAX_ANSWER_BYTES,
    MAX_ANSWER_LENGTH, MAX_CHOICE_VALUE_BYTES, MAX_DISMISS_KIND_BYTES, MAX_DISMISS_PARAMS_BYTES,
    MAX_DISMISS_SETTLE_SECONDS, MAX_QUESTIONS, QUESTION_OPERATION, QuestionOutcome,
    QuestionRequest, QuestionSpec, fits_length,
};
use crate::runtime::call_log::{Payload, Side, record_payload};
use crate::runtime::effects;
use crate::runtime::fuel;
use crate::runtime::host::{
    NoAnswerReason, abi_arg, fatal_host_error, no_answer_error, quota_exceeded_error,
    register_host_value_async, type_error,
};
use crate::runtime::intrinsic_types::build_intrinsic_types;
use crate::stdlib::session::value;
use crate::stdlib::shared::check_and_approve_call_refusing_main;
use crate::{
    Dispatch, IndexSignature, MethodOverload, PackageDeclaration, Param, PropertySig, Span, Type,
    TypeKind, TypeSymbol, ValueKind, ValueSymbol,
};

pub const MODULE_NAME: &str = "submilli:human";
/// The capability every `ask` is checked against.
pub const CAPABILITY: &str = "human.ask";

/// Why a sensitive question is refused to `main`, a Function included, whatever the policy says.
const SENSITIVE_MAIN_REFUSAL: &str = "a sensitive question asks for a credential, which only a package may receive; no policy can grant main-module access";

/// Bounds on the question a program writes, so every host can show it; they match
/// what the embedders store. The bounds on what a host hands back (an answer, a choice
/// value) are public beside [`QuestionSpec::check_answer`], which embedders use too.
const MAX_TEXT_BYTES: usize = 4 * 1024;
const MAX_CHOICES: usize = 20;
const MAX_CHOICE_LABEL_BYTES: usize = 256;
const MAX_CHOICE_DESCRIPTION_BYTES: usize = 1024;
/// The longest a program may ask a host to wait.
const MAX_TIMEOUT: Duration = Duration::from_secs(30 * 24 * 60 * 60);

pub fn package_declaration() -> PackageDeclaration {
    let mut defs = PackageDeclaration::with_package(MODULE_NAME);
    insert_choice(&mut defs);
    insert_questions(&mut defs);
    insert_options(&mut defs);
    insert_answers(&mut defs);
    let options_param = || {
        Param::with_default(
            "options",
            Type::union(vec![interface_ref("AskOptions"), Type::Undefined]),
            crate::DefaultValue::Undefined,
        )
    };
    defs.values.insert(
        "ask".to_string(),
        ValueSymbol {
            name: "ask".to_string(),
            mangled_name: crate::mangle::package_symbol(MODULE_NAME, "ask"),
            declaration_span: Span::at(crate::FileId::HUMAN),
            kind: ValueKind::Function {
                overloads: vec![MethodOverload {
                    generics: Default::default(),
                    params: vec![
                        Param::new("questions", crate::stdlib::read_only_array(alias_ref("Question"))),
                        options_param(),
                    ],
                    ret: interface_ref("Answers"),
                    predicate: None,
                }],
                generics: Default::default(),
                params: vec![Param::new("question", alias_ref("Question")), options_param()],
                ret: alias_ref("Answer"),
                type_predicate: None,
                doc: doc(
                    "/**\n * Ask a person one `question` or an array of 1 to 10 `questions` and wait for the answers: text, or what they picked from `choices`.\n *\n * Passing a single `Question` returns one `Answer`. Passing a `Question[]` array (1 to 10 required questions) returns `Answers` with `answers` in the same order.\n *\n * The call goes to the person the run acts for (`to: \"human\"`, the default), or to an administrator (`to: \"admin\"`). The wait survives restarts and does not count as running time. It lasts until `timeout` (such as `\"10m\"`), which the host caps by its own approval timeout, its default.\n *\n * Throws a catchable `NoAnswerError` when there is no answer: `reason` is `\"declined\"` (the person said no; `message` holds what they said instead), `\"expired\"`, or `\"unanswerable\"` (this run cannot ask anyone). An empty array, more than 10 questions, a question that is empty, marks a choice question `sensitive`, or breaks a bound (text 4 KiB; 1 to 20 choices with unique values; a value or label non-empty and at most 256 bytes, a description 1 KiB; `maxLength` a whole number from 1 to 65536; `initial` non-blank, within `maxLength`, and never on a `sensitive` question) throws a `TypeError`, and so does a `timeout` over 30 days.\n *\n * A text answer longer than `maxLength` UTF-16 code units, or any answer that does not fit its question, throws `NoAnswerError` with reason `\"unanswerable\"`.\n *\n * `sensitive: true` asks for a credential, such as a sign-in code. Only a package may ask one: from `main`, including a Function (which runs as `main`), any call containing a sensitive question throws `PermissionDeniedError` whatever the policy says. Sensitive answers are never logged.\n * @param question What to ask, and how it is answered.\n * @param options Whom to ask, and how long to wait.\n * @capability human.ask { to: $options.to, answer: $question.answer, sensitive: $question.sensitive, count: number }\n */",
                ),
            },
            type_only: false,
        },
    );
    defs
}

pub fn install(linker: &mut Linker<StoreData>) -> wasmtime::Result<()> {
    let engine = linker.engine().clone();
    let intr = build_intrinsic_types(&engine)?;
    // A union of object shapes or array, an optional object, and the answer all cross
    // the boundary as the universal `(ref null $Object)` lowering.
    let object = ValType::Ref(RefType::new(
        true,
        HeapType::ConcreteStruct(intr.object.clone()),
    ));
    register_host_value_async(
        linker,
        MODULE_NAME,
        crate::mangle::package_symbol(MODULE_NAME, "ask"),
        FuncType::new(&engine, [object.clone(), object.clone()], [object]),
        |caller, params| {
            Box::pin(async move {
                let asked = read_questions(caller, abi_arg(params, 0)?).await?;
                let options = read_options(caller, abi_arg(params, 1)?).await?;
                ask(caller, asked, options).await
            })
        },
    )
}

struct AskedQuestions {
    questions: Vec<QuestionSpec>,
    /// `true` when the caller passed a `Question[]` array (even of length 1),
    /// returning `Answers`; `false` when the caller passed one `Question`,
    /// returning `Answer`.
    batch: bool,
}

async fn ask(
    caller: &mut wasmtime::Caller<'_, StoreData>,
    asked: AskedQuestions,
    options: AskOptions,
) -> wasmtime::Result<Val> {
    let any_sensitive = asked.questions.iter().any(QuestionSpec::is_sensitive);
    let count = asked.questions.len();
    let answer_kind = if count == 1 {
        asked.questions[0].answer_kind()
    } else {
        "form"
    };
    let context = serde_json::json!({
        "to": options.approver.as_str(),
        "answer": answer_kind,
        "sensitive": any_sensitive,
        "count": count,
    });
    let refusal = any_sensitive.then_some(SENSITIVE_MAIN_REFUSAL);
    let (principal, ticket) =
        check_and_approve_call_refusing_main(caller, CAPABILITY, context.clone(), refusal).await?;
    record_payload(&*caller, ticket, Side::Request, || {
        let body = if asked.questions.len() == 1 {
            asked.questions[0].text().as_bytes().to_vec()
        } else {
            let texts: Vec<&str> = asked.questions.iter().map(QuestionSpec::text).collect();
            serde_json::to_vec(&texts).unwrap_or_default()
        };
        Payload::meta(context.clone()).with_owned_body(body)
    });
    let Some(provider) = caller.data().ask_provider.clone() else {
        return Err(no_answer_error(
            NoAnswerReason::Unanswerable,
            "this run cannot ask a person: its host has no way to reach one",
        ));
    };
    let request = QuestionRequest {
        approver: options.approver,
        caller: principal,
        questions: asked.questions,
        timeout: options.timeout,
        dismiss_when: options.dismiss_when,
    };
    let questions_for_log = request.questions.clone();
    // Holds the effect's id once its outcome is recorded in this run's history:
    // not when it was replayed, and not without a history.
    let recorded = Arc::new(OnceLock::new());
    let outcome = effects::execute(caller, QUESTION_OPERATION, request, {
        let provider = provider.clone();
        let recorded = recorded.clone();
        move |caller, effect_id, request| {
            Box::pin(async move {
                let waited = Instant::now();
                let outcome = provider.ask(effect_id.clone(), &request).await;
                let data = caller.data_mut();
                data.clock_paused = data.clock_paused.saturating_add(waited.elapsed());
                let outcome = outcome.map_err(|error| match error {
                    AskError::QuotaExceeded { message } => {
                        quota_exceeded_error(format!("{CAPABILITY}: {message}"))
                    }
                    AskError::Cancelled => {
                        fatal_host_error(format!("{CAPABILITY}: the question was cancelled"))
                    }
                })?;
                if caller.data().effects.is_some() {
                    let _ = recorded.set(effect_id);
                }
                Ok(fitting(&request, outcome))
            })
        }
    })
    .await?;
    if let Some(effect_id) = recorded.get() {
        provider.recorded(effect_id);
    }
    record_payload(&*caller, ticket, Side::Response, || {
        response_payload(&outcome, &questions_for_log)
    });
    match outcome {
        QuestionOutcome::Answered(answer) => {
            if asked.batch {
                answers_value(caller, &answer, count)
            } else {
                answer_value(caller, &answer)
            }
        }
        QuestionOutcome::Declined { message } => {
            let message = message
                .filter(|message| !message.trim().is_empty())
                .unwrap_or_else(|| "the person declined to answer".to_owned());
            Err(no_answer_error(NoAnswerReason::Declined, message))
        }
        QuestionOutcome::Expired => Err(no_answer_error(
            NoAnswerReason::Expired,
            "nobody answered before the deadline",
        )),
        QuestionOutcome::Unanswerable { message } => {
            Err(no_answer_error(NoAnswerReason::Unanswerable, message))
        }
        QuestionOutcome::Dismissed { reason, .. } => {
            let message = if reason.trim().is_empty() {
                "the declared blocker cleared".to_owned()
            } else {
                reason
            };
            Err(no_answer_error(NoAnswerReason::Dismissed, message))
        }
    }
}

/// `outcome`, unless it is an answer that does not fit `request`: a host defect,
/// recorded as unanswerable so the program never sees a choice it did not offer, nor
/// who answered or when beyond what a host can hold. A decline on a request with any
/// sensitive question loses its message, which may be the credential typed in the wrong
/// place, before the history records it; so does a decline message longer than
/// [`MAX_ANSWER_BYTES`]. An unanswerable outcome's message is cut to that bound.
fn fitting(request: &QuestionRequest, outcome: QuestionOutcome) -> QuestionOutcome {
    match outcome {
        QuestionOutcome::Declined { message }
            if request.any_sensitive()
                || message.as_ref().is_some_and(|m| m.len() > MAX_ANSWER_BYTES) =>
        {
            QuestionOutcome::Declined { message: None }
        }
        QuestionOutcome::Unanswerable { message } => QuestionOutcome::Unanswerable {
            message: bounded(message),
        },
        QuestionOutcome::Dismissed {
            reason,
            dismissed_at_unix_ms,
        } => QuestionOutcome::Dismissed {
            reason: bounded(reason),
            dismissed_at_unix_ms,
        },
        QuestionOutcome::Answered(answer) => match answer_problem(request, &answer) {
            None => QuestionOutcome::Answered(answer),
            Some(problem) => QuestionOutcome::Unanswerable {
                message: format!("the host's answer does not fit the question: {problem}"),
            },
        },
        outcome => outcome,
    }
}

/// What makes the host's `answer` unusable, in words that never quote it.
fn answer_problem(request: &QuestionRequest, answer: &AnswerSpec) -> Option<String> {
    if answer.answered_by.len() > MAX_ANSWER_BYTES {
        return Some("who answered is longer than any answer".into());
    }
    if instant(answer.answered_at_unix_ms).is_none() {
        return Some("when it was answered is past any time a timestamp holds".into());
    }
    request.check_answers(&answer.values).err()
}

/// `message`, cut at a character boundary to [`MAX_ANSWER_BYTES`].
fn bounded(mut message: String) -> String {
    if message.len() > MAX_ANSWER_BYTES {
        let end = (0..=MAX_ANSWER_BYTES)
            .rev()
            .find(|&at| message.is_char_boundary(at))
            .unwrap_or(0);
        message.truncate(end);
    }
    message
}

/// What the call log keeps of an outcome: never any sensitive answer's value.
fn response_payload(outcome: &QuestionOutcome, questions: &[QuestionSpec]) -> Payload<'static> {
    match outcome {
        QuestionOutcome::Answered(answer) => {
            let any_sensitive = questions.iter().any(QuestionSpec::is_sensitive);
            let all_sensitive = questions.iter().all(QuestionSpec::is_sensitive);
            let meta = if any_sensitive {
                serde_json::json!({
                    "outcome": "answered",
                    "sensitive": true,
                    "answered_by": answer.answered_by,
                })
            } else {
                serde_json::json!({
                    "outcome": "answered",
                    "answered_by": answer.answered_by,
                })
            };
            if all_sensitive {
                Payload::meta(meta)
            } else if questions.len() == 1 {
                let body = answer
                    .values
                    .first()
                    .and_then(|value| serde_json::to_vec(value).ok())
                    .unwrap_or_default();
                Payload::meta(meta).with_owned_body(body)
            } else {
                let slots: Vec<serde_json::Value> = questions
                    .iter()
                    .zip(&answer.values)
                    .map(|(question, value)| {
                        if question.is_sensitive() {
                            serde_json::Value::Null
                        } else {
                            serde_json::to_value(value).unwrap_or(serde_json::Value::Null)
                        }
                    })
                    .collect();
                Payload::meta(meta).with_owned_body(serde_json::to_vec(&slots).unwrap_or_default())
            }
        }
        QuestionOutcome::Declined { .. } => {
            Payload::meta(serde_json::json!({ "outcome": "declined" }))
        }
        QuestionOutcome::Expired => Payload::meta(serde_json::json!({ "outcome": "expired" })),
        QuestionOutcome::Unanswerable { .. } => {
            Payload::meta(serde_json::json!({ "outcome": "unanswerable" }))
        }
        QuestionOutcome::Dismissed { .. } => {
            Payload::meta(serde_json::json!({ "outcome": "dismissed" }))
        }
    }
}

fn answer_value_fields(value: &AnswerValue) -> serde_json::Map<String, serde_json::Value> {
    let mut fields = serde_json::Map::new();
    match value {
        AnswerValue::Text { text } => {
            fields.insert("answer".into(), "text".into());
            fields.insert("text".into(), text.clone().into());
        }
        AnswerValue::Choice { selected, other } => {
            fields.insert("answer".into(), "choice".into());
            fields.insert("selected".into(), selected.clone().into());
            if let Some(other) = other.as_ref().filter(|other| !other.trim().is_empty()) {
                fields.insert("other".into(), other.clone().into());
            }
        }
    }
    fields
}

/// The program's `Answer`: `{ answer, text | selected, other?, answeredBy, answeredAt }`.
/// The person has answered, so building it settles fuel rather than refusing.
fn answer_value(
    caller: &mut wasmtime::Caller<'_, StoreData>,
    answer: &AnswerSpec,
) -> wasmtime::Result<Val> {
    let [value] = answer.values.as_slice() else {
        return Err(fatal_host_error(format!(
            "{CAPABILITY}: expected 1 recorded answer, got {}",
            answer.values.len()
        )));
    };
    let mut fields = answer_value_fields(value);
    fields.insert("answeredBy".into(), answer.answered_by.clone().into());
    // `fitting` refused an answer whose time a timestamp cannot hold before it was recorded.
    let Some(answered_at) = instant(answer.answered_at_unix_ms) else {
        return Err(fatal_host_error(format!(
            "{CAPABILITY}: the recorded answer's time is out of range"
        )));
    };
    fields.insert("answeredAt".into(), iso(answered_at).into());
    let units: Vec<u16> = serde_json::Value::Object(fields)
        .to_string()
        .encode_utf16()
        .collect();
    fuel::settle_result(caller, |caller| value::deserialize(caller, &units))
}

/// The program's `Answers`: `{ answers: AnswerValue[], answeredBy, answeredAt }`.
/// The person has answered, so building it settles fuel rather than refusing.
fn answers_value(
    caller: &mut wasmtime::Caller<'_, StoreData>,
    answer: &AnswerSpec,
    expected_count: usize,
) -> wasmtime::Result<Val> {
    if answer.values.len() != expected_count {
        return Err(fatal_host_error(format!(
            "{CAPABILITY}: expected {expected_count} recorded answer(s), got {}",
            answer.values.len()
        )));
    }
    let Some(answered_at) = instant(answer.answered_at_unix_ms) else {
        return Err(fatal_host_error(format!(
            "{CAPABILITY}: the recorded answer's time is out of range"
        )));
    };
    let answers: Vec<serde_json::Value> = answer
        .values
        .iter()
        .map(|value| serde_json::Value::Object(answer_value_fields(value)))
        .collect();
    let mut fields = serde_json::Map::new();
    fields.insert("answers".into(), serde_json::Value::Array(answers));
    fields.insert("answeredBy".into(), answer.answered_by.clone().into());
    fields.insert("answeredAt".into(), iso(answered_at).into());
    let units: Vec<u16> = serde_json::Value::Object(fields)
        .to_string()
        .encode_utf16()
        .collect();
    fuel::settle_result(caller, |caller| value::deserialize(caller, &units))
}

/// The instant `unix_ms` milliseconds after the Unix epoch; `None` past what a
/// timestamp holds.
fn instant(unix_ms: u64) -> Option<jiff::Timestamp> {
    i64::try_from(unix_ms)
        .ok()
        .and_then(|ms| jiff::Timestamp::from_millisecond(ms).ok())
}

/// `2026-11-24T09:30:00.000Z`.
fn iso(at: jiff::Timestamp) -> String {
    at.strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
}

/// The question as a program wrote it. A value of a wider type may carry other keys,
/// which are ignored, as the type checker allows; but `sensitive` on a choice question
/// is refused, so it can never silently ask for a credential as an ordinary question.
#[derive(Deserialize)]
#[serde(tag = "answer", rename_all = "snake_case")]
enum WrittenQuestion {
    Text {
        text: String,
        sensitive: Option<bool>,
        initial: Option<String>,
        /// Read as any number, so a fraction or a negative is refused by `answer_length`
        /// with the rule, not by the reader.
        #[serde(rename = "maxLength")]
        max_length: Option<f64>,
    },
    Choice {
        text: String,
        choices: Vec<Choice>,
        multiple: Option<bool>,
        other: Option<bool>,
        sensitive: Option<serde::de::IgnoredAny>,
    },
}

#[derive(Deserialize, Default)]
struct WrittenOptions {
    to: Option<String>,
    timeout: Option<String>,
    #[serde(rename = "dismissWhen")]
    dismiss_when: Option<WrittenDismissCondition>,
}

fn present_json_value<'de, D>(deserializer: D) -> Result<Option<serde_json::Value>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(Some(Deserialize::deserialize(deserializer)?))
}

#[derive(Deserialize)]
struct WrittenDismissCondition {
    kind: String,
    params: serde_json::Value,
    #[serde(
        default,
        rename = "settleSeconds",
        deserialize_with = "present_json_value"
    )]
    settle_seconds: Option<serde_json::Value>,
}

struct AskOptions {
    approver: Approver,
    timeout: Option<Duration>,
    dismiss_when: Option<DismissConditionSpec>,
}

async fn read_questions(
    caller: &mut wasmtime::Caller<'_, StoreData>,
    val: &Val,
) -> wasmtime::Result<AskedQuestions> {
    let raw: serde_json::Value = read_json(caller, val, "question").await?;
    match raw {
        serde_json::Value::Array(items) => {
            if items.is_empty() {
                return Err(type_error("ask: `questions` must not be empty"));
            }
            if items.len() > MAX_QUESTIONS {
                return Err(type_error(format!(
                    "ask: at most {MAX_QUESTIONS} questions may be asked at once, not {}",
                    items.len()
                )));
            }
            let mut questions = Vec::with_capacity(items.len());
            for (index, item) in items.into_iter().enumerate() {
                let written: WrittenQuestion = serde_json::from_value(item).map_err(|error| {
                    type_error(format!(
                        "ask: invalid question {}: {error}",
                        index.saturating_add(1)
                    ))
                })?;
                questions.push(parse_written_question(written)?);
            }
            Ok(AskedQuestions {
                questions,
                batch: true,
            })
        }
        serde_json::Value::Object(_) => {
            let written: WrittenQuestion = serde_json::from_value(raw)
                .map_err(|error| type_error(format!("ask: invalid question: {error}")))?;
            Ok(AskedQuestions {
                questions: vec![parse_written_question(written)?],
                batch: false,
            })
        }
        _ => Err(type_error(
            "ask: invalid question: expected a question object or array of questions",
        )),
    }
}

fn parse_written_question(written: WrittenQuestion) -> wasmtime::Result<QuestionSpec> {
    let question = match written {
        WrittenQuestion::Text {
            text,
            sensitive,
            initial,
            max_length,
        } => QuestionSpec::Text {
            text,
            sensitive: sensitive.unwrap_or(false),
            initial,
            max_length: max_length
                .map(answer_length)
                .transpose()
                .map_err(|problem| type_error(format!("ask: {problem}")))?,
        },
        WrittenQuestion::Choice {
            sensitive: Some(_), ..
        } => {
            return Err(type_error(
                "ask: a choice question cannot be `sensitive`; ask for a credential with `answer: \"text\"`",
            ));
        }
        WrittenQuestion::Choice {
            text,
            choices,
            multiple,
            other,
            sensitive: None,
        } => QuestionSpec::Choice {
            text,
            choices,
            multiple: multiple.unwrap_or(false),
            other: other.unwrap_or(false),
        },
    };
    check_question(&question).map_err(|problem| type_error(format!("ask: {problem}")))?;
    Ok(question)
}

/// The bounds every host can show. Checked before anything is asked, so a malformed
/// question never reaches a person.
fn check_question(question: &QuestionSpec) -> Result<(), String> {
    let text = question.text();
    if text.trim().is_empty() {
        return Err("the question's `text` is empty".into());
    }
    if text.len() > MAX_TEXT_BYTES {
        return Err(format!(
            "the question's `text` is longer than {MAX_TEXT_BYTES} bytes"
        ));
    }
    let choices = match question {
        QuestionSpec::Text {
            sensitive,
            initial,
            max_length,
            ..
        } => return check_initial(*sensitive, initial.as_deref(), *max_length),
        QuestionSpec::Choice { choices, .. } => choices,
    };
    if choices.is_empty() || choices.len() > MAX_CHOICES {
        return Err(format!(
            "a choice question needs between 1 and {MAX_CHOICES} `choices`, not {}",
            choices.len()
        ));
    }
    let mut seen = BTreeSet::new();
    for choice in choices {
        if choice.value.trim().is_empty() || choice.value.len() > MAX_CHOICE_VALUE_BYTES {
            return Err(format!(
                "a choice's `value` must be non-empty and at most {MAX_CHOICE_VALUE_BYTES} bytes"
            ));
        }
        if choice
            .label
            .as_ref()
            .is_some_and(|label| label.trim().is_empty() || label.len() > MAX_CHOICE_LABEL_BYTES)
        {
            return Err(format!(
                "a choice's `label` must be non-empty and at most {MAX_CHOICE_LABEL_BYTES} bytes"
            ));
        }
        if choice
            .description
            .as_ref()
            .is_some_and(|description| description.len() > MAX_CHOICE_DESCRIPTION_BYTES)
        {
            return Err(format!(
                "a choice's `description` is longer than {MAX_CHOICE_DESCRIPTION_BYTES} bytes"
            ));
        }
        if !seen.insert(choice.value.as_str()) {
            return Err(format!(
                "two choices have the value {:?}; values must be unique",
                choice.value
            ));
        }
    }
    Ok(())
}

/// A written `maxLength` as a length: a whole number from 1 to [`MAX_ANSWER_LENGTH`].
fn answer_length(written: f64) -> Result<u32, String> {
    if written.fract() != 0.0 || !(1.0..=f64::from(MAX_ANSWER_LENGTH)).contains(&written) {
        return Err(format!(
            "`maxLength` must be a whole number from 1 to {MAX_ANSWER_LENGTH}"
        ));
    }
    // A whole number within `1..=MAX_ANSWER_LENGTH`, so it converts exactly.
    Ok(written as u32)
}

/// A text question's `initial` is text the person could send as is: non-blank and within
/// the answer's bounds. A credential is never prefilled.
fn check_initial(
    sensitive: bool,
    initial: Option<&str>,
    max_length: Option<u32>,
) -> Result<(), String> {
    let Some(initial) = initial else {
        return Ok(());
    };
    if sensitive {
        return Err("a sensitive question cannot have an `initial` answer".into());
    }
    if initial.trim().is_empty() {
        return Err("`initial` is empty".into());
    }
    if initial.len() > MAX_ANSWER_BYTES {
        return Err(format!("`initial` is longer than {MAX_ANSWER_BYTES} bytes"));
    }
    if max_length.is_some_and(|max| !fits_length(initial, max)) {
        return Err("`initial` is longer than the question's `maxLength`".into());
    }
    Ok(())
}

async fn read_options(
    caller: &mut wasmtime::Caller<'_, StoreData>,
    val: &Val,
) -> wasmtime::Result<AskOptions> {
    let written: WrittenOptions = if crate::runtime::prelude::undefined::is_nullish(caller, val)? {
        WrittenOptions::default()
    } else {
        read_json(caller, val, "options").await?
    };
    let approver = match written.to.as_deref() {
        None | Some("human") => Approver::Human,
        Some("admin") => Approver::Admin,
        Some(other) => {
            return Err(type_error(format!(
                "ask: `to` must be \"human\" or \"admin\", not {other:?}"
            )));
        }
    };
    let timeout = written
        .timeout
        .as_deref()
        .map(parse_timeout)
        .transpose()
        .map_err(|problem| type_error(format!("ask: {problem}")))?;
    let dismiss_when = written
        .dismiss_when
        .map(parse_dismiss_condition)
        .transpose()
        .map_err(|problem| type_error(format!("ask: {problem}")))?;
    Ok(AskOptions {
        approver,
        timeout,
        dismiss_when,
    })
}

/// Validates a declarative `dismissWhen` condition before it reaches the embedder.
fn parse_dismiss_condition(
    written: WrittenDismissCondition,
) -> Result<DismissConditionSpec, String> {
    let kind = written.kind;
    if kind.is_empty() || kind.len() > MAX_DISMISS_KIND_BYTES {
        return Err(format!(
            "`dismissWhen.kind` must be 1 to {MAX_DISMISS_KIND_BYTES} ASCII characters"
        ));
    }
    let mut bytes = kind.bytes();
    let first_ok = bytes.next().is_some_and(|b| b.is_ascii_lowercase());
    let rest_ok = bytes
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-'));
    if !first_ok || !rest_ok {
        return Err(
            "`dismissWhen.kind` must start with a lowercase letter and use only [a-z0-9._-]".into(),
        );
    }
    let Some(map) = written.params.as_object() else {
        return Err("`dismissWhen.params` must be a plain object".into());
    };
    for (key, value) in map {
        if key.is_empty() {
            return Err("`dismissWhen.params` keys must not be empty".into());
        }
        let valid_value = match value {
            serde_json::Value::String(_)
            | serde_json::Value::Number(_)
            | serde_json::Value::Bool(_) => true,
            serde_json::Value::Array(items) => items
                .iter()
                .all(|item| matches!(item, serde_json::Value::String(_))),
            _ => false,
        };
        if !valid_value {
            return Err(format!(
                "`dismissWhen.params.{key}` must be a string, number, boolean, or string[]"
            ));
        }
    }
    let encoded = serde_json::to_string(&written.params)
        .map_err(|_| "`dismissWhen.params` is not serializable".to_owned())?;
    if encoded.len() > MAX_DISMISS_PARAMS_BYTES {
        return Err(format!(
            "`dismissWhen.params` is longer than {MAX_DISMISS_PARAMS_BYTES} bytes"
        ));
    }
    let settle_err = || {
        format!(
            "`dismissWhen.settleSeconds` must be a whole number from 0 to {MAX_DISMISS_SETTLE_SECONDS}"
        )
    };
    let settle_seconds = match written.settle_seconds {
        None => None,
        Some(serde_json::Value::Number(num)) => {
            let raw = num
                .as_f64()
                .filter(|v| {
                    v.fract() == 0.0 && (0.0..=f64::from(MAX_DISMISS_SETTLE_SECONDS)).contains(v)
                })
                .ok_or_else(settle_err)?;
            Some(raw as u32)
        }
        Some(_) => return Err(settle_err()),
    };
    Ok(DismissConditionSpec {
        kind,
        params: written.params,
        settle_seconds,
    })
}

/// `90s`, `10m`, `2h`: a positive whole number and a unit, as blueprints write
/// durations, up to [`MAX_TIMEOUT`].
fn parse_timeout(raw: &str) -> Result<Duration, String> {
    let digits_end = raw.find(|c: char| !c.is_ascii_digit()).unwrap_or(raw.len());
    let (digits, unit) = raw.split_at(digits_end);
    if digits.is_empty() {
        return Err(format!("`timeout` {raw:?} is not <number><s|m|h>"));
    }
    // Only digits remain, so a failed parse is a number too large for any unit.
    let amount: Option<u64> = digits.parse().ok();
    let seconds = match unit {
        "s" => amount,
        "m" => amount.and_then(|amount| amount.checked_mul(60)),
        "h" => amount.and_then(|amount| amount.checked_mul(3_600)),
        _ => return Err(format!("`timeout` {raw:?} needs a unit: s, m or h")),
    };
    let timeout = seconds
        .map(Duration::from_secs)
        .filter(|timeout| *timeout <= MAX_TIMEOUT)
        .ok_or_else(|| format!("`timeout` {raw:?} is longer than 30 days"))?;
    if timeout.is_zero() {
        return Err("`timeout` must be longer than zero".into());
    }
    Ok(timeout)
}

/// A guest object read as JSON into `T`. A shape the types would have refused
/// arrives only through a cast, and is a `TypeError`.
async fn read_json<T: serde::de::DeserializeOwned>(
    caller: &mut wasmtime::Caller<'_, StoreData>,
    val: &Val,
    what: &str,
) -> wasmtime::Result<T> {
    let units = value::serialize(caller, val).await?;
    fuel::charge(&mut *caller, fuel::PARSE, units.len() as u64)?;
    let text = String::from_utf16(&units)
        .map_err(|_| type_error(format!("ask: the {what} holds a lone surrogate")))?;
    serde_json::from_str(&text).map_err(|error| type_error(format!("ask: invalid {what}: {error}")))
}

fn doc(text: &str) -> Option<crate::DocComment> {
    crate::doc(crate::FileId::HUMAN, text)
}

fn interface_ref(name: &str) -> Type {
    Type::InterfaceRef {
        mangled: crate::mangle::package_symbol(MODULE_NAME, name),
        package: crate::Package(MODULE_NAME.to_string()),
        name: name.to_string(),
        args: Vec::new(),
    }
}

fn alias_ref(name: &str) -> Type {
    Type::AliasRef {
        mangled: crate::mangle::package_symbol(MODULE_NAME, name),
        package: crate::Package(MODULE_NAME.to_string()),
        name: name.to_string(),
        args: Vec::new(),
    }
}

fn property(ty: Type, optional: bool, text: &str) -> PropertySig {
    PropertySig {
        ty,
        readonly: true,
        optional,
        intrinsic: false,
        doc: doc(text),
    }
}

fn literal(text: &str) -> Type {
    Type::StringLiteral(text.to_string())
}

fn insert_interface(
    defs: &mut PackageDeclaration,
    name: &str,
    properties: BTreeMap<String, PropertySig>,
    text: &str,
) {
    defs.types.insert(
        name.to_string(),
        TypeSymbol {
            name: name.to_string(),
            mangled_name: crate::mangle::package_symbol(MODULE_NAME, name),
            declaration_span: Span::at(crate::FileId::HUMAN),
            kind: TypeKind::Interface {
                extends: Vec::new(),
                index: None,
                more_indexes: Vec::new(),
                generics: Default::default(),
                methods: BTreeMap::new(),
                properties,
                call: None,
                construct: None,
                dispatch: Dispatch::VTable,
                doc: doc(text),
            },
            type_only: false,
        },
    );
}

fn insert_alias(defs: &mut PackageDeclaration, name: &str, ty: Type, text: &str) {
    defs.types.insert(
        name.to_string(),
        TypeSymbol {
            name: name.to_string(),
            mangled_name: crate::mangle::package_symbol(MODULE_NAME, name),
            declaration_span: Span::at(crate::FileId::HUMAN),
            kind: TypeKind::Alias {
                generics: Default::default(),
                ty,
                doc: doc(text),
            },
            type_only: false,
        },
    );
}

fn insert_choice(defs: &mut PackageDeclaration) {
    insert_interface(
        defs,
        "Choice",
        BTreeMap::from([
            (
                "value".to_string(),
                property(
                    Type::String,
                    false,
                    "/** What `selected` holds when this choice is picked. Unique within the question. */",
                ),
            ),
            (
                "label".to_string(),
                property(
                    Type::String,
                    true,
                    "/** What the person sees; `value` when absent. */",
                ),
            ),
            (
                "description".to_string(),
                property(
                    Type::String,
                    true,
                    "/** A line under the label, saying what the choice means. */",
                ),
            ),
        ]),
        "/** One option of a choice question. */",
    );
}

fn insert_questions(defs: &mut PackageDeclaration) {
    insert_interface(
        defs,
        "TextQuestion",
        BTreeMap::from([
            (
                "text".to_string(),
                property(
                    Type::String,
                    false,
                    "/** The question, as the person reads it. */",
                ),
            ),
            (
                "answer".to_string(),
                property(literal("text"), false, "/** Answered with text. */"),
            ),
            (
                "sensitive".to_string(),
                property(
                    Type::Boolean,
                    true,
                    "/** The answer is a credential, such as a sign-in code: only a package may ask, and the answer is never logged or shown back. */",
                ),
            ),
            (
                "initial".to_string(),
                property(
                    Type::String,
                    true,
                    "/** Text the answer starts from, which the person may edit or send as is; never on a `sensitive` question. */",
                ),
            ),
            (
                "maxLength".to_string(),
                property(
                    Type::Number,
                    true,
                    "/** The longest answer, in UTF-16 code units as `string.length` counts them: a whole number from 1 to 65536. */",
                ),
            ),
        ]),
        "/** A question answered with text. */",
    );
    insert_interface(
        defs,
        "ChoiceQuestion",
        BTreeMap::from([
            (
                "text".to_string(),
                property(
                    Type::String,
                    false,
                    "/** The question, as the person reads it. */",
                ),
            ),
            (
                "answer".to_string(),
                property(
                    literal("choice"),
                    false,
                    "/** Answered by picking from `choices`. */",
                ),
            ),
            (
                "choices".to_string(),
                property(
                    crate::stdlib::read_only_array(interface_ref("Choice")),
                    false,
                    "/** What the person may pick: 1 to 20, with unique values. */",
                ),
            ),
            (
                "multiple".to_string(),
                property(
                    Type::Boolean,
                    true,
                    "/** Whether the person may pick several, rather than one (the default). */",
                ),
            ),
            (
                "other".to_string(),
                property(
                    Type::Boolean,
                    true,
                    "/** The person may also write an answer of their own, in `other`. */",
                ),
            ),
        ]),
        "/** A question answered by picking from choices. */",
    );
    insert_alias(
        defs,
        "Question",
        Type::union(vec![
            interface_ref("TextQuestion"),
            interface_ref("ChoiceQuestion"),
        ]),
        "/** What `ask` asks: a `TextQuestion` or a `ChoiceQuestion`, told apart by `answer`. */",
    );
}

fn insert_options(defs: &mut PackageDeclaration) {
    insert_alias(
        defs,
        "DismissParamValue",
        Type::union(vec![
            Type::String,
            Type::Number,
            Type::Boolean,
            crate::stdlib::read_only_array(Type::String),
        ]),
        "/** Scalar or string-array parameter value inside `DismissCondition.params`. */",
    );
    let params_record = Type::Object {
        fields: BTreeMap::new(),
        index: Some(IndexSignature {
            string_keyof_includes_number: false,
            key: Box::new(Type::String),
            value: Box::new(alias_ref("DismissParamValue")),
            readonly: false,
        }),
        more_indexes: Vec::new(),
    };
    insert_interface(
        defs,
        "DismissCondition",
        BTreeMap::from([
            (
                "kind".to_string(),
                property(
                    Type::String,
                    false,
                    "/** Host-supported blocker-cleared condition name (for example, `\"browser.page_cleared\"`). */",
                ),
            ),
            (
                "params".to_string(),
                property(
                    params_record,
                    false,
                    "/** Structured, non-secret predicate parameters validated by the host evaluator (at most 2 KiB as JSON). */",
                ),
            ),
            (
                "settleSeconds".to_string(),
                property(
                    Type::Number,
                    true,
                    "/** Whole seconds (0 to 60) the condition must stay cleared before auto-dismissing; defaults to the host's settle window. */",
                ),
            ),
        ]),
        "/** Optional declarative condition allowing the host to auto-dismiss an unanswered question when its blocker clears on its own, provided no human has taken interactive control. */",
    );
    insert_interface(
        defs,
        "AskOptions",
        BTreeMap::from([
            (
                "to".to_string(),
                property(
                    Type::union(vec![literal("human"), literal("admin")]),
                    true,
                    "/** Whom to ask: the person the run acts for (`\"human\"`, the default) or an administrator (`\"admin\"`). */",
                ),
            ),
            (
                "timeout".to_string(),
                property(
                    Type::String,
                    true,
                    "/** How long to wait, such as `\"90s\"`, `\"10m\"` or `\"2h\"`, capped by the host's approval timeout, which is also the default. */",
                ),
            ),
            (
                "dismissWhen".to_string(),
                property(
                    interface_ref("DismissCondition"),
                    true,
                    "/** Optional host-evaluated condition that auto-dismisses the question with `NoAnswerError` (`reason = \"dismissed\"`) if the blocker clears while unanswered and no human has taken control. */",
                ),
            ),
        ]),
        "/** Whom `ask` asks, how long it waits, and when a cleared blocker may auto-dismiss it. */",
    );
}

fn insert_answers(defs: &mut PackageDeclaration) {
    let answered_by = || {
        property(
            Type::String,
            false,
            "/** Who answered, as the host names them, such as `\"user:dana\"`. */",
        )
    };
    let answered_at = || {
        property(
            Type::String,
            false,
            "/** When they answered: an ISO 8601 instant in UTC. */",
        )
    };
    insert_interface(
        defs,
        "TextAnswerValue",
        BTreeMap::from([
            (
                "answer".to_string(),
                property(literal("text"), false, "/** Answered with text. */"),
            ),
            (
                "text".to_string(),
                property(Type::String, false, "/** What the person wrote. */"),
            ),
        ]),
        "/** The answer value for one `TextQuestion` in a multi-question `ask`. */",
    );
    insert_interface(
        defs,
        "ChoiceAnswerValue",
        BTreeMap::from([
            (
                "answer".to_string(),
                property(literal("choice"), false, "/** Answered by picking. */"),
            ),
            (
                "selected".to_string(),
                property(
                    Type::Array(Box::new(Type::String)),
                    false,
                    "/** The `value` of each choice picked, at most one unless the question allowed `multiple`, and none only when the person wrote `other` instead. */",
                ),
            ),
            (
                "other".to_string(),
                property(
                    Type::String,
                    true,
                    "/** The person's own answer, when the question allowed `other` and they wrote one, beside or instead of a pick. */",
                ),
            ),
        ]),
        "/** The answer value for one `ChoiceQuestion` in a multi-question `ask`. */",
    );
    insert_alias(
        defs,
        "AnswerValue",
        Type::union(vec![
            interface_ref("TextAnswerValue"),
            interface_ref("ChoiceAnswerValue"),
        ]),
        "/** One answer in `Answers.answers`: a `TextAnswerValue` or a `ChoiceAnswerValue`, told apart by `answer`. */",
    );
    insert_interface(
        defs,
        "TextAnswer",
        BTreeMap::from([
            (
                "answer".to_string(),
                property(literal("text"), false, "/** Answered with text. */"),
            ),
            (
                "text".to_string(),
                property(Type::String, false, "/** What the person wrote. */"),
            ),
            ("answeredBy".to_string(), answered_by()),
            ("answeredAt".to_string(), answered_at()),
        ]),
        "/** The answer to a `TextQuestion`. */",
    );
    insert_interface(
        defs,
        "ChoiceAnswer",
        BTreeMap::from([
            (
                "answer".to_string(),
                property(literal("choice"), false, "/** Answered by picking. */"),
            ),
            (
                "selected".to_string(),
                property(
                    Type::Array(Box::new(Type::String)),
                    false,
                    "/** The `value` of each choice picked, at most one unless the question allowed `multiple`, and none only when the person wrote `other` instead. */",
                ),
            ),
            (
                "other".to_string(),
                property(
                    Type::String,
                    true,
                    "/** The person's own answer, when the question allowed `other` and they wrote one, beside or instead of a pick. */",
                ),
            ),
            ("answeredBy".to_string(), answered_by()),
            ("answeredAt".to_string(), answered_at()),
        ]),
        "/** The answer to a `ChoiceQuestion`. */",
    );
    insert_alias(
        defs,
        "Answer",
        Type::union(vec![
            interface_ref("TextAnswer"),
            interface_ref("ChoiceAnswer"),
        ]),
        "/** What single-question `ask` returns: a `TextAnswer` or a `ChoiceAnswer`, told apart by `answer`. */",
    );
    insert_interface(
        defs,
        "Answers",
        BTreeMap::from([
            (
                "answers".to_string(),
                property(
                    Type::Array(Box::new(alias_ref("AnswerValue"))),
                    false,
                    "/** One answer per question, in the same order as `questions`. */",
                ),
            ),
            ("answeredBy".to_string(), answered_by()),
            ("answeredAt".to_string(), answered_at()),
        ]),
        "/** What multi-question `ask` returns: `answers` in question order, plus who answered and when. */",
    );
}

#[cfg(test)]
mod tests;
