# Konzept: Gegencheck (Refutation) für blockierende Findings

Status: Entwurf. Noch nicht implementiert.
Branch: `feat/refute-blocking`.

## 1. Ziel und Hebel

Der teuerste Fehler des Tools ist ein **falsch blockierendes Finding**: Ein
P0/P1-Finding stoppt einen Merge, obwohl der Code in seinem Kontext korrekt ist
– weil der Aufrufer den Fehler behandelt, eine Konfiguration den Pfad
abschaltet, ein Framework die Ausnahme abfängt oder die Sprachsemantik den
Fehler unmöglich macht.

Genau dort liegt der größte Hebel: Die Zahl der blockierenden Findings pro Lauf
ist klein (in der Kampagne 1–4, siehe `docs/agentic-vs-baseline.md`). Wenn jedes
davon vor der Ausgabe einen kurzen, gezielten Gegencheck bekommt, kostet das
wenig und entfernt die Blockade, die den Nutzer am meisten stört.

Die Prioritätsentscheidung selbst bleibt deterministisch (`Policy::score`). Der
Gegencheck ist eine **explizite, evidenzgebundene Korrektur** an genau dieser
Entscheidung – er kann sie nur senken, nie heben, und nur mit Beleg.

## 2. Normative Regel

> Ein Finding ist **refutierbar**, wenn es blockieren würde. Es wird auf **P2
> herabgestuft oder verworfen**, wenn ein zweiter, adversarialer Durchgang es
> anhand des Codes mit belegter Evidenz widerlegt.

Kandidatenmenge:

```
refutable(f) = fail_on.contains(f.priority)
            && (!baseline_aware || f.baseline_status ∈ {new, changed})
            && f.agreement.as_ref().is_none_or(|a| a.quorum)   // Multi-Run-Gate
```

Verdikte:

| Verdikt   | Bedingung                                   | Aktion (Default)                         |
|-----------|---------------------------------------------|------------------------------------------|
| `refuted` | mindestens ein **gültiges** Evidenz-Zitat   | Priorität → P2 (oder entfernen)          |
| `stands`  | Widerlegung scheitert                       | Priorität bleibt, blockt weiter          |
| `unsure`  | Evidenz reicht nicht / Validierung scheitert| Priorität bleibt, blockt weiter          |

Grundsätze:

* **Beweislast liegt beim Widerleger.** `refuted` ohne gültiges
  `path:line`-Zitat ist ungültig und wird zu `unsure`.
* **Nur abwärts.** Der Gegencheck kann eine Priorität senken oder unverändert
  lassen, niemals erhöhen und niemals ein neues Finding erzeugen.
* **Fail-safe blockierend.** Fehler, Timeout, Budget-Erschöpfung oder
  Provider-Ausfall ⇒ `unsure` ⇒ das Finding blockt wie bisher. Der Gegencheck
  darf eine Blockade nur entfernen, wenn er erfolgreich war.
* **Kein Priority-Leak.** Der Widerleger sieht Pattern, Pfad, Zeilen, Facts,
  Nachricht und Evidenz, aber **keine Priorität** – konsistent mit dem
  Dedup-Prompt (`prompts/dedup.md`).
* **Nicht-deterministisch, aber nachvollziehbar.** Der Gegencheck ist ein
  Modellaufruf. Er wird als eigener Schritt mit Modell, Prompt-Hash,
  Schema-Hash und Usage protokolliert, damit die Abweichung von der Policy
  sichtbar bleibt.

## 3. Ablauf und Reihenfolge

Der Gegencheck läuft **nach dem Scoring, nach der Baseline und nach dem
Agreement-Gate**, aber **vor** der endgültigen `blocks`-Entscheidung. So wird
nur geprüft, was tatsächlich blockieren würde – das ist die günstigste und
kleinste Menge.

Single-Run (`Reviewer::run`, `src/review.rs`):

```
score → baseline → refute(blocking) → blocks → Artefakte
```

Multi-Run (`MultiReviewer::run`, `src/review/multi.rs`):

```
union → score → annotate_agreement → baseline
      → refute(blocking, quorum) → blocks → Artefakte
```

Wichtig: Der Gegencheck läuft **einmal auf der Union**, nicht pro Lauf. Läufe
werden also nicht vervielfacht.

Verworfene Alternative: alle P0/P1 vor dem Agreement-Gate widerlegen. Teurer und
verschwendet Aufrufe auf Findings, die ohnehin kein Quorum haben.

## 4. Datenmodell

### 4.1 `src/model.rs`

```rust
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Refutation {
    /// `refuted`, `stands` or `unsure`.
    pub verdict: String,
    pub reason: String,
    /// Belege, die der Widerleger angeführt hat. Leer bei `stands`/`unsure`.
    pub evidence: Vec<Evidence>,
    pub model: String,
    pub prompt_sha256: String,
    pub schema_sha256: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage: Option<Value>,
}
```

`ScoredFinding` bekommt:

```rust
/// Priorität vor dem Gegencheck, nur gesetzt wenn er sie geändert hat.
#[serde(default, skip_serializing_if = "Option::is_none")]
pub priority_before_refutation: Option<Priority>,
#[serde(default, skip_serializing_if = "Option::is_none")]
pub refutation: Option<Refutation>,
```

`None` bei `score`, `gym` und wenn der Gegencheck aus ist – das Verhalten ist
dann exakt wie heute. Die `blocks`-Logik ändert sich **nicht**: Ein
herabgestuftes Finding ist P2 und fällt damit aus `fail_on`.

### 4.2 Summaries

`MultiRunReport` (und `RunReport` im Single-Run) bekommen:

```rust
pub refutation: RefutationSummary,
```

```rust
pub struct RefutationSummary {
    /// `blocking` (nur blockierende Kandidaten) oder `off`.
    pub mode: String,
    pub model: String,
    pub candidates: usize,
    pub refuted: usize,
    pub dropped: usize,
    pub stands: usize,
    pub unsure: usize,
    /// Kandidaten, deren Evidenz die Validierung nicht bestanden hat.
    pub invalid_evidence: usize,
    pub calls: usize,
    pub usage: Vec<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}
```

`AgreementSummary.blocking` bleibt der Zähler des Gates; `blocking`/`exit_code`
im Report werden **nach** dem Gegencheck berechnet und spiegeln damit das
Endergebnis.

## 5. Provider- und Tool-Vertrag

Der Review-Loop bietet heute fest die vier Review-Tools
(`review_tools_for`, `src/providers/mod.rs:584`). Für den Gegencheck braucht es
dieselben Lese-Tools plus ein **anderes** Submission-Tool. Der Provider bekommt
eine generische Runde:

```rust
/// Eine agentische Runde mit explizitem Systemprompt und Tool-Set. Der
/// Default scheitert laut; der HTTP-Provider baut die Anfrage daraus, und
/// Test-Doubles implementieren sie.
async fn agentic_round(
    &self,
    system_prompt: &str,
    tools: &Value,
    messages: &[Value],
) -> Result<Completion, ProviderError> {
    let _ = (system_prompt, tools, messages);
    Err(ProviderError::request(
        "provider does not support the agentic_round contract",
    ))
}
```

Neu daneben:

* `refutation_contract() -> Result<ToolContract>` – Tool
  `submit_refutation`, Schema `schemas/refutation.schema.json`, Systemprompt
  `prompts/refute.md`.
* `refutation_tools_for(profile) -> Result<Value>` – `read_file`,
  `list_files`, `search` plus `submit_refutation`.

Schema (`schemas/refutation.schema.json`):

```json
{
  "type": "object",
  "additionalProperties": false,
  "required": ["verdict", "reason", "evidence"],
  "properties": {
    "verdict": { "enum": ["refuted", "stands", "unsure"] },
    "reason": { "type": "string" },
    "evidence": {
      "type": "array",
      "items": {
        "type": "object",
        "additionalProperties": false,
        "required": ["path", "line", "quote"],
        "properties": {
          "path": { "type": "string" },
          "line": { "type": "integer" },
          "quote": { "type": "string" }
        }
      }
    }
  }
}
```

## 6. Der Gegencheck-Loop

Ein kleiner, harter agentischer Loop – dieselbe Form wie `run_round`
(`src/review/round.rs:463`), aber viel enger:

```
messages = [system(refute.md), user(Finding + Evidenz + Auftrag)]
for runde in 1..=refute_steps:
    completion = provider.agentic_round(system_prompt, refutation_tools, messages)
    dispatch:
      read_file | list_files | search  -> Tool-Ergebnis anhängen, weiter
      submit_refutation                -> Schema + Evidenz prüfen, fertig
      Prosa                            -> genau eine Nudge, dann aufgeben
Budget verletzt / Provider-Fehler / keine Submission
    -> Verdikt "unsure" (Finding blockt weiter)
```

Guardrails analog zum Review-Loop:

* **Mindestens ein Read vor der Submission.** Sonst ist es keine Prüfung,
  sondern eine Behauptung (vgl. die `reads == 0`-Sperre in `round.rs`).
* Eigener Lese-/Kontext-Byte-Budgettopf, deutlich kleiner als der Review-Loop
  (`MAX_CONTEXT_READ_BYTES` = 1 MiB); Vorschlag 256 KiB pro Finding.
* Identische Tool-Calls werden erkannt (Stall-Schutz), Budgets sind harte
  Stopps.
* `refute_steps` (Default 8) begrenzt die Runden, `refute_max` (Default 10) die
  Anzahl Kandidaten pro Lauf.

Der Widerleger darf **nicht** auf die Reasoning-Kette des ursprünglichen
Reviews zugreifen – nur auf das Finding. Das verhindert Verankerung.

## 7. Evidenz-Validierung

Ein `refuted` zählt nur, wenn jedes angeführte Zitat gegen die Quelle
verifiziert werden kann, mit derselben Prüfung, die schon Findings validiert
(`semantic_errors`/`source_line`, `src/review.rs`): Pfad existiert, Zeile
existiert, Zitat kommt an dieser Zeile vor. Schlägt auch nur ein Zitat fehl,
wird das Verdikt auf `unsure` gesetzt und `invalid_evidence` erhöht. Damit kann
das Modell ein Finding nicht mit erfundener Evidenz wegdiskutieren.

## 8. Cache und Reproduzierbarkeit

* `refute-cache.jsonl`, Schlüssel = SHA-256 über Finding-Inhalt **und**
  Repo-Baum (`repo_tree`/`repo_head` aus `RunEnvironment`). Anders als beim
  Dedup entscheidet Code außerhalb des Findings, also muss die Revision in den
  Schlüssel. Ein zweiter Lauf über dieselbe Revision bekommt dieselben
  Verdikte ohne Modellaufruf.
* `refutation.jsonl` hält pro Kandidat Verdikt, Grund, Evidenz, Modell,
  Prompt-/Schema-Hash und Usage – auch für verworfene oder fehlgeschlagene
  Aufrufe, damit die Kosten nie verschwinden.
* Prompt- und Schema-Hash werden in `run.json` festgehalten, wie beim Review
  und beim Dedup.

## 9. Kosten

* Nur blockierende Kandidaten, in der Regel 1–4 pro Lauf.
* Ein Kandidat kostet 1–`refute_steps` Modellrunden mit kleinem Kontext.
* Eigene Usage-Summe in `run.json` und `refutation.jsonl`; die CLI druckt eine
  Zeile „refute: N candidate(s), X refuted, K tokens, $C“.
* Harte Obergrenze `refute_max`; darüber wird nicht widerlegt (Finding bleibt
  blockierend).

## 10. Artefakte und Reporting

| Artefakt | Zusatz |
|---|---|
| `findings.scored.json` | `refutation`, `priority_before_refutation` |
| `findings.jsonl` | `refuted`, `refutation_verdict`, `priority_before_refutation` |
| `refutation.jsonl` | eine Zeile pro Kandidat |
| `run.json` / `run-N/run.json` | `refutation`-Summary |
| `review.md` | herabgestuftes Finding markiert: „refuted by counter-check — <reason>“ mit Beleg |
| `results.sarif` | `properties.refutation`, `properties.priorityBeforeRefutation` |
| CLI | ADVISORY/REFUTED-Marker und Kostenzeile |

Ein herabgestuftes Finding bleibt sichtbar; es verschwindet nur bei
`--refute-action drop`.

## 11. CLI

```
--refute <blocking|off>     Default blocking (nur blockierende Kandidaten)
--refute-model <MODEL>      Default: Review-Modell; ein günstigeres ist erlaubt
--refute-max <N>            Default 10 Kandidaten pro Lauf
--refute-steps <N>          Default 8 Runden pro Kandidat
--refute-action <downgrade|drop>   Default downgrade (P2)
--refute-cache <FILE>       Default <output>/refute-cache.jsonl
```

`--runs 1` und `score`/`gym`: `score` hat keinen Provider und überspringt den
Gegencheck; `--runs 1` widerlegt die blockierenden Findings des einen Laufs.

## 12. Randfälle

1. **Gegencheck-Fehler** ⇒ `unsure` ⇒ blockt. Nie stillschweigend freigeben.
2. **`--refute off`** ⇒ keine Felder, Verhalten exakt wie heute.
3. **Baseline-aware**: Ein `known` P0 blockiert ohnehin nicht und ist kein
   Kandidat.
4. **Agreement-Gate**: nur Quorum-Findings sind Kandidaten; ein advisory P1
   wird nicht widerlegt.
5. **`--refute-action drop`**: Finding wird entfernt, aber der Vorgang bleibt in
   `refutation.jsonl` und `run.json` nachvollziehbar.
6. **Evidenz zeigt auf gelöschte/verschobene Zeile** (Diff-Review): Validierung
   schlägt fehl ⇒ `unsure`.
7. **Modell widerspricht der Policy ohne Beleg** ⇒ `unsure`.
8. **Doppelte Kandidaten** (identischer Fingerprint) werden dedupliziert, bevor
   widerlegt wird.

## 13. Messplan (der eigentliche Hebel)

Der Nutzen muss belegt werden, nicht behauptet:

* **Gym-Korpus** (`src/gym.rs`, `docs/gym.md`): A/B mit `--refute off` vs.
  `--refute blocking`. Kennzahlen: Precision/Recall, und speziell die
  **False-Blocking-Rate** (benigne Fälle, die P0/P1 werden) sowie **verlorene
  echte Defekte** (Recall-Verlust).
* **Kampagnen-Revision** (`docs/agentic-vs-baseline.md`): Anteil der
  blockierenden Anker, die der Gegencheck entzieht, und ob darunter echte
  Defekte sind.
* Akzeptanzkriterium (Vorschlag): False-Blocking sinkt deutlich, Recall fällt um
  höchstens ~1–2 Punkte, Kosten pro Lauf steigen um < ~15 %.

## 14. Tests

* Kandidatenauswahl: P0/P1 + Baseline + Quorum; P2/P3 und advisory werden nicht
  angefasst.
* `refuted` mit gültiger Evidenz ⇒ P2, `priority_before_refutation` gesetzt,
  `blocks()` false.
* `refuted` mit ungültiger Evidenz ⇒ `unsure`, blockt.
* `stands` ⇒ blockt.
* Provider-Fehler/Budget ⇒ `unsure`, blockt.
* `--refute off` ⇒ keine Felder, Output byte-identisch zu heute.
* `--refute-action drop` ⇒ Finding entfernt, aber protokolliert.
* Cache-Treffer ⇒ kein Modellaufruf, gleiches Verdikt.
* Schema- und Evidenz-Validierung des Refutation-Ergebnisses.
* Usage wird in `refutation.jsonl` und `run.json` summiert.

## 15. Offene Entscheidungen

1. **Default**: `--refute blocking` an (Hebel, aber Kosten) oder opt-in?
2. **Aktion**: P2-Downgrade (empfohlen, wie angefragt) vs. Drop vs.
   Nicht-blockierend-Flag bei erhaltener P1 (konsistent zum Agreement-Gate)?
3. **Umfang**: nur P1 oder P0+P1? (Der Titel sagt „blockierend“, die Anfrage
   „P1“.)
4. **Granularität**: ein Loop pro Finding (empfohlen) vs. Batching pro Datei.
5. **Modell**: Review-Modell (empfohlen) oder günstigeres Zweitmodell?
6. **Cache über Revisionen**: nur gleiche Revision (empfohlen) oder global?
7. **Tie-Break**: bei `unsure` ein dritter Aufruf (nein, zu teuer) oder blocken
   (empfohlen)?
