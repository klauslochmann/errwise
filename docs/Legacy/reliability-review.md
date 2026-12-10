# Extending the review vocabulary to reliability

> **Policy era.** Written while findings carried a `P0`–`P3` priority from the
> built-in policy. The policy, the submission's `facts` and the `score`
> subcommand were later removed: the model reports a rule id, a location,
> evidence and a message, and the project's rule file decides what blocks.
> The mechanism and the measurements below are otherwise unchanged; where they
> name a priority or a policy rule, read it as history.


> **Historical.** Measured on the loop errwise used to own. The loop is Thegan's
> now (see [review-engine.md](review-engine.md)); the numbers stand as
> measurements, the mechanics have moved.

## Question

Errwise's EH01–EH12 vocabulary came from exception-handling research. The
question here is whether three reliability sources justify additional
line-level review categories, without turning the reviewer into an unbounded
architecture critic.

The acceptance test for a new category is deliberately strict:

1. the defect must have a visible source-level mechanism, not just an absent
   best practice;
2. there must be a benign twin that the prompt can distinguish from the defect;
3. the existing eight facts must be enough for deterministic prioritisation;
4. a finding must cite the line that shows the problem, not a line that merely
   fails to show a safeguard.

## Source assessment

### Shao et al.: FL framework bugs

Weijie Shao, Yuyang Gao, Fu Song, Sen Chen, Lingling Fan and JingZhu He,
“A Comprehensive Empirical Study of Bugs in Open-Source Federated Learning
Frameworks” (2023), classify 1,119 bugs from 17 federated-learning frameworks
into 12 symptoms, 12 root causes and 18 fix patterns.
[arXiv:2308.05014v2](https://arxiv.org/abs/2308.05014v2) ·
[DOI](https://doi.org/10.48550/arXiv.2308.05014).

Useful for Errwise:

- the separation between symptoms (what is observed), root causes (what is
  wrong) and fix patterns (how it was repaired) supports Errwise's existing
  separation between evidence, pattern ID and policy rule;
- concurrency errors are a distinct root cause, with configuration and logic
  fixes, which supports a concurrency category only where the code shows the
  unsynchronised access;
- hangs, memory leaks and performance degradation are symptoms, not root
  causes. A review category must point at the mechanism behind them instead of
  labelling the symptom.

Not imported:

- privacy leakage, security vulnerability and flaky-test symptoms belong to
  different review disciplines;
- assignment, condition, computation, API, dependency and documentation
  categories are either too broad for a conservative first-pass reviewer or
  already partially covered by EH patterns;
- build/installation and FL-framework-specific functionality categories do not
  generalise to the language-independent review target.

### Ma et al.: distributed deep-learning bugs

Xiaoxue Ma, Wanwei Zhan, Jiale Chen, Yishu Li, Jacky Keung and Federica Sarro,
“A Comprehensive Study of Bugs in Modern Distributed Deep Learning Systems"
(2025), study 849 issues from DeepSpeed, Megatron-LM and Colossal-AI and derive
34 symptoms, 28 root causes and six fix patterns.
[arXiv:2512.20345](https://arxiv.org/abs/2512.20345) ·
[DOI](https://doi.org/10.48550/arXiv.2512.20345).

Useful for Errwise:

- communication connection/timeout errors and hangs are concrete distributed
  failure modes; the generalisable source-level question is whether an
  external operation has a visible deadline or cancellation path;
- memory/resource exhaustion and memory-management root causes motivate
  looking for unbounded accumulation, not for “uses a lot of memory”;
- the paper maps root causes to fix patterns instead of treating every symptom
  as a code defect. Most environment, dependency, launcher and version fixes
  are therefore explicitly outside this review vocabulary.

Not imported:

- package build/import, launcher, CUDA/NCCL, framework-version and dependency
  categories are environment-specific;
- “tune the distributed API”, “manage versions” and similar fix patterns are
  not findings a source reviewer can prove from one line;
- performance symptoms without a visible unbounded mechanism remain out of
  scope.

### Burdiuzha: practitioner reliability guidance

Roman Burdiuzha, “Software Reliability Engineering: SRE, DevOps, SLIs & SLOs”
(Gart Solutions, published 2026-05-20, modified 2026-11-25), is practitioner
guidance rather than an empirical bug study.
[gartsolutions.com/software-reliability](https://gartsolutions.com/software-reliability/).

It supplies the design rules that the empirical papers do not provide in
source-review form:

- retrying a failed operation should be safe, so APIs and message handlers
  should be idempotent;
- unbounded retry loops should become exponential backoff with jitter and
  retry limits;
- synchronous external calls without a timeout should get a timeout;
- queues and connection pools need bounds.

This is the direct basis for RE13–RE15. It also gives the benign twins: an
idempotency key, an explicit deadline, a fixed retry budget and a bounded read
are not defects.

The article also discusses circuit breakers, bulkheads, SLOs, error budgets,
observability and Kubernetes probes. Those are valuable operational practices
but are not imported as “missing X” findings: a single source file rarely
proves that the surrounding platform does not already provide them.

## Resulting vocabulary

| ID | Name | Required evidence | Benign twin |
|---|---|---|---|
| RE13 | Non-idempotent retry | A retry/redelivery repeats a non-idempotent effect and no idempotency key, deduplication or conditional write is visible | Idempotency key or deduplication visible in the path |
| RE14 | Missing timeout or I/O bound | An external operation can wait without a visible deadline or cancellation path | Explicit client timeout or bounded read |
| RE15 | Unbounded retry or resource growth | A loop accumulates work/resources or repeats with no visible bound | `Read::take`, size check or fixed attempt budget |
| RE16 | Uncoordinated concurrent access | Shared mutable state is accessed without required synchronisation, or a lock spans a blocking/re-entrant call | Atomic operation, mutex-protected access, or caller-supplied exclusive access |

RE starts at 13 so every existing EH number and every historical fingerprint
remains stable. `RE` is a namespace, not a claim that the sources use these
IDs.

## Policy treatment

The pattern is not a severity. The rules live in the `reliability` scope
(policy `reliability` v0.2.0, RE rules only) and in the `all` scope (policy
`error-handling-and-reliability` v0.4.0, both vocabularies):

| Rule | Pattern | P1 only when | Otherwise |
|---|---|---|---|
| `eh-r07` | RE13 | `data_class` is money or business_critical | `eh-r12` |
| `eh-r08` | RE14 | failure point is network and blast radius is service/system | `eh-r12` |
| `eh-r09` | RE15 | blast radius is service/system | `eh-r12` |
| `eh-r10` | RE16 | material failure effect and money/business-critical data | `eh-r12` |
| `eh-r12` | RE13–RE16 | a concrete failure effect (crash, hang, silent wrong value or persisted value, data loss, partial write, auth bypass, leak) | deterministic P2 |

The model supplies the facts; the policy decides. An unknown decisive fact
uses the existing unverified downgrade path.

`eh-r12` is the RE middle band. `eh-r07`–`eh-r10` gate on money or
business-critical data and on a service/system blast radius; those gates are
cut for a networked service and a local tool never satisfies them, so a
concrete reliability defect without material-impact evidence previously
matched no rule and fell through to the catch-all as a non-blocking P2. It now
grades P1 and blocks under the default `--fail-on P0,P1`. `degraded_only` and
`unknown` are excluded: the first is the weakest effect and `eh-r06` grades it
P3 when the path is tested and observed, the second is not evidence. The band
sits after `eh-r07`–`eh-r10`, so a material case still reaches its specific
rule, and it is identical in the `reliability` and `all` policies so a
finding's priority does not depend on which scope ran.

## Measurement

The gym gets five reliability defects and six benign twins in
`tests/fixtures/gym/src/reliability.rs`; `cases.json` holds the exact ranges.
The scoring question is two-sided:

- did the reviewer find the visible mechanism (recall)?
- did it leave the safe implementation alone (false positives)?

A single run on 2026-12-07 with
`deepseek/deepseek-v4.1-flash`, pinned to `cohere`, temperature 0,
`--scope reliability`, found all five reliability defects and flagged none of
the six twins. That scope does not grade the EH cases, so the EH count of the
same run (32 of 47) is reported by an `error-handling` score of the same
artifacts. It must not be compared with the historical 38/47 without repeating
both arms: prompt changes and run-to-run variance are confounded in a single
sample. The gym remains a synthetic mechanism test, not a production precision
estimate.
