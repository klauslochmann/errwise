# Konzept: Gegencheck (Refutation) für blockierende Findings

> **Policy era.** Written while findings carried a `P0`–`P3` priority from the
> built-in policy. The policy, the submission's `facts` and the `score`
> subcommand were later removed: the model reports a rule id, a location,
> evidence and a message, and the project's rule file decides what blocks.
> The mechanism and the measurements below are otherwise unchanged; where they
> name a priority or a policy rule, read it as history.


Status: umgesetzt.
Branch: `feat/refute-blocking`.

> **Nachtrag:** Der Gegencheck läuft per Default jetzt über **alle** Findings
> (`--refute all`), nicht nur die blockierenden — ein Verdikt auf den
> niedrigprioren Findings ist so nützlich wie eines auf den Blockern, und ein
> ungeprüftes Finding ist eines, das niemand zu widerlegen versucht hat. Der
> Kandidaten-Deckel `refute_max` ist von 10 auf **50** gestiegen. `--refute
> blocking` schränkt weiter auf die blockierenden Kandidaten ein, `--refute off`
> überspringt den Lauf. Die Beschreibung unten ist der ursprüngliche Entwurf und
> bleibt für den `blocking`-Modus gültig.

> **Nachtrag 2 — Evidenz-Validierung entfernt.** Abschnitt 7 unten beschreibt,
> wie ein `refuted` an seinen Zitaten gemessen wird. Das ist **weg**: ein Modell
> eine Quellzeile exakt reproduzieren zu lassen ist eine Transkriptionsaufgabe,
> die es zuverlässig verfehlt, und ein Transkriptionsfehler darf ein erwogenes
> `refuted` nicht in ein `unsure` verwandeln. Das Verdikt wird so aufgezeichnet,
> wie das Modell es gibt; die Zitate werden mitgeschrieben, aber nicht geprüft,
> und `evidence` ist im Schema nicht mehr Pflicht. Was bleibt: `require_inspection`
> — der Turn muss etwas gelesen haben, bevor er antwortet. `invalid_evidence`
> gibt es nicht mehr in `RefutationSummary` und `run.json`.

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
Entscheidung – er kann sie nur entschärfen, nie verschärfen, und nur mit Beleg.
Er ändert **keine Priorität**; er setzt ein Nicht-blockierend-Flag, genau wie
das Agreement-Gate es tut. Die Aussage „Findings can vary. Priorities don’t.“
bleibt damit unverändert wahr.

## 2. Normative Regel

> Ein Finding ist **refutierbar**, wenn es blockieren würde. Ein zweiter,
> adversarialer Durchgang prüft es anhand des Codes. Widerlegt er es mit
> belegter Evidenz, wird es **nicht blockierend** gemeldet; die Priorität
> bleibt.

Kandidatenmenge:

```
refutable(f) = blocks(f)   // fail_on + baseline (+ agreement.quorum, sobald es das Gate gibt)
```

Umgesetzt ist die Auswahl über `ScoredFinding::blocks`. Das Agreement-Gate
(`feat/agreement-gate`) ist auf diesem Branch nicht enthalten; sobald es landet,
engt dieselbe Bedingung die Kandidatenmenge automatisch auf Findings mit Quorum
ein, ohne Änderung am Gegencheck.

Verdikte und Wirkung:

| Verdikt   | Bedingung                                    | Wirkung                              |
|-----------|----------------------------------------------|--------------------------------------|
| `refuted` | mindestens ein **gültiges** Evidenz-Zitat    | Priorität bleibt, blockt **nicht**   |
| `stands`  | Widerlegung scheitert                        | blockt wie bisher                    |
| `unsure`  | Evidenz reicht nicht / Validierung scheitert | blockt wie bisher                    |

`blocks()` wird damit:

```
blocks(f) = fail_on.contains(f.priority)
          && baseline-eligible
          && agreement.quorum (oder kein Gate)
          && f.refutation.verdict != "refuted"
```

Grundsätze:

* **Beweislast liegt beim Widerleger.** `refuted` ohne gültiges
  `path:line`-Zitat ist ungültig und wird zu `unsure`.
* **Nur entschärfen.** Der Gegencheck kann eine Blockade entfernen oder
  unverändert lassen, niemals eine Priorität erhöhen und niemals ein neues
  Finding erzeugen.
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

impl Refutation {
    pub fn refuted(&self) -> bool {
        self.verdict == "refuted"
    }
}
```

`ScoredFinding` bekommt:

```rust
#[serde(default, skip_serializing_if = "Option::is_none")]
pub refutation: Option<Refutation>,
```

`None` bei `score`, `gym` und wenn der Gegencheck aus ist – das Verhalten ist
dann exakt wie heute: `findings.scored.json`, `findings.jsonl` und `run.json`
sind bei `--refute off` byte-identisch zu einem Lauf vor dem Gegencheck (die
Summary wird per `skip_serializing_if` weggelassen, die Refutation-Felder nur
bei gesetztem `refutation` geschrieben). Die Priorität wird **nicht** verändert,
es gibt also kein `priority_before_refutation`. `blocks()` verundet den
Agreement-Quorum mit dem Gegencheck:

```rust
self.agreement.as_ref().is_none_or(|a| a.quorum)
    && !self.refutation.as_ref().is_some_and(|r| r.refuted())
```

### 4.2 Summaries

`MultiRunReport` (und `RunReport` im Single-Run) bekommen:

```rust
pub refutation: RefutationSummary,
```

```rust
pub struct RefutationSummary {
    /// `all` (jedes Finding), `blocking` (nur blockierende Kandidaten) oder `off`.
    pub mode: String,
    pub model: String,
    pub candidates: usize,
    pub refuted: usize,
    pub stands: usize,
    pub unsure: usize,
    /// Kandidaten, deren Evidenz die Validierung nicht bestanden hat.
    pub invalid_evidence: usize,
    pub cache_hits: usize,
    pub calls: usize,
    pub usage: Vec<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}
```

`AgreementSummary.blocking` bleibt der Zähler des Gates; `blocking`/`exit_code`
im Report werden **nach** dem Gegencheck berechnet und spiegeln damit das
Endergebnis: `blocking = gate_blocking − refuted`.

## 5. Provider- und Tool-Vertrag

Der Review-Loop bietet heute fest die vier Review-Tools
Für den Gegencheck braucht es dieselben Lese-Tools plus ein **anderes**
Submission-Tool. Beides kommt aus derselben Quelle wie beim Review:
`review::agent::run_turn` fährt Thegans Loop, die Registry bietet Thegans
`read` und `grep` (read-only) plus das Submission-Tool, und alles andere ist per
Filter aus. Der Unterschied ist ein Parameter:

* `refutation_contract() -> Result<ToolContract>` – Tool
  `submit_refutation`, Schema `schemas/refutation.schema.json`, Systemprompt
  `prompts/refute.md`. Die Spec des Werkzeugs wird daraus gebaut.

Das Modell ist per Default das Review-Modell; ein eigenes `--refute-model` ist
möglich.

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

Ein Turn von Thegans Loop – dieselbe Form wie ein Review-Unit, aber viel enger,
und **ein Turn pro Finding**:

```
user = Finding + Evidenz + Auftrag   (Systemprompt: prompts/refute.md)
Werkzeuge: Thegans `read` und `grep` (read-only) + `submit_refutation`
ein Turn, `refute_steps` Runden Budget

read | grep              -> Tool-Ergebnis, weiter
submit_refutation        -> Schema + Evidenz prüfen; gültig ⇒ angenommen,
                            sonst die Fehler als Tool-Ergebnis zurück
keine gültige Submission -> Verdikt "unsure" (Finding blockt weiter)
```

Guardrails:

* **Mindestens ein Read vor der Submission.** Sonst ist es keine Prüfung,
  sondern eine Behauptung. Das prüft errwise selbst, im Submission-Handler.
* `refute_steps` (Default 100) ist das Rundenbudget eines Counter-Checks,
  `refute_max` (Default 50) die Anzahl Kandidaten pro Lauf.
* Findings werden vor dem Turn dedupliziert (gleicher Fingerprint ⇒ ein Turn).

**Weggefallen mit der eigenen Schleife:** der eigene Lese-Byte-Topf
(`REFUTE_READ_BYTES`), der Stall-Schutz über identische Calls, die Prosa-Nudge
und die Transport-Retry-Zählung. Rundenbudget, Wiederholungen und Kompaktierung
sind Thegans; ein Transportfehler wird dort wiederholt, nicht hier.

Der Widerleger darf **nicht** auf die Reasoning-Kette des ursprünglichen
Reviews zugreifen – nur auf das Finding. Das verhindert Verankerung.

## 7. Evidenz-Validierung

Ein `refuted` zählt nur, wenn jedes angeführte Zitat gegen die Quelle
verifiziert werden kann, mit derselben Prüfung, die schon Findings validiert
(`semantic_errors`/`source_line`, `src/review.rs`): Pfad existiert, Zeile
existiert, Zitat kommt an dieser Zeile vor. Schlägt auch nur ein Zitat fehl,
wird das Verdikt auf `unsure` gesetzt und `invalid_evidence` erhöht. Damit kann
das Modell ein Finding nicht mit erfundener Evidenz wegdiskutieren.

Nur ein `refuted` stützt sich auf die Zitate, also wird auch nur `refuted` an
ihnen gemessen. Bei `stands`/`unsure` wird die Evidenz verworfen und nicht
validiert: eine Paraphrase darf ein blockierendes `stands` nicht in ein
`unsure` mit umgeschriebener Begründung verwandeln.

## 8. Cache

Der Cache speichert Verdikte, damit ein wiederholter Review über **dieselbe
Revision** nicht erneut bezahlt.

Ein Verdikt hängt von zwei Dingen ab:

1. **dem Finding** – Pattern, Pfad, Zeilen, Facts, Nachricht, Evidenz (die
   Frage),
2. **dem Code, den der Widerleger lesen kann** – Aufrufer, Config, Sprache (die
   Antwortgrundlage).

Der Schlüssel enthält deshalb beide, plus die Identität der gestellten Frage und
des antwortenden Modells:

```
key = sha256(
  "errwise-refute-v1"        // Formatversion
  finding_content_hash       // kanonisches JSON des Findings
  source_revision_hash       // Code, den der Widerleger lesen kann
  refute_prompt_sha256       // die gestellte Frage
  refute_schema_sha256       // das erwartete Antwortformat
  model                      // wer geantwortet hat
)
```

**Warum die Revision hineinmuss.** Die Finding-Evidenz enthält nur die eigenen
Zeilen, der Widerleger liest aber außerhalb. Bleibt `write_ledger` byte-identisch
und wickelt der Aufrufer es jetzt in `try/except`, sieht das Finding gleich aus,
das korrekte Verdikt kippt aber von `stands` zu `refuted`. Ohne Revision im
Schlüssel würde ein alter `refuted`-Eintrag eine neue Revision stillschweigend
freigeben. **Entscheidung: nur gleiche Revision, kein Wiederverwenden über
Commits hinweg.**

**`source_revision_hash`:**
* Diff-Review: der aufgelöste Head-Commit (`repo_head`) – exakt und
  unveränderlich.
* Repo-Review: `repo_tree` (SHA-256 über die gelesenen Dateien). Strenger wäre
  ein Hash über *alle* Dateien, die die `Source` liefern kann, weil der
  Widerleger Aufrufer außerhalb der Review-Menge liest; `repo_tree` ist der
  pragmatische Fallback.

**Warum Prompt/Schema/Modell hineinmüssen.** Ändert sich `prompts/refute.md`
oder das Schema, ist es eine andere Frage; ein günstigeres Zweitmodell gibt
andere Antworten. Ohne diese Teile würde ein alter Eintrag eine Antwort auf eine
nicht mehr gestellte Frage liefern.

**Was gecacht wird – und was nicht:**
* Gecacht: `refuted`, `stands`, `unsure`, sofern die Submission Schema **und**
  Evidenz-Validierung bestanden hat.
* **Nicht** gecacht: Transportfehler, Budget-Erschöpfung, ungültige Evidenz.
  Diese werden zur Laufzeit zu `unsure` (blockt), dürfen aber den Cache nicht
  vergiften – der nächste Lauf versucht es erneut.

**Format und Ort:** `refute-cache.jsonl` (Default `<output>/refute-cache.jsonl`),
eine Zeile pro Eintrag mit Key, Verdikt, Grund, Evidenz, Modell, Hashes und
Revision. Treffer werden als `cache_hits` gezählt und kosten nichts. Die Datei
wird wie der Dedup-Cache komplett neu geschrieben (`save_cache`-Muster).

`refutation.jsonl` ist dagegen ein **append-only Live-Log**, damit ein Lauf
während eines Modellaufrufs beobachtbar ist: eine `start`-Zeile mit Modus,
Modell und Kandidatenzahl, dann je Kandidat eine `candidate`/`start`-Zeile
(Fingerprint, Pfad, Zeilen, Priorität, `elapsed_ms`) **vor** dem Aufruf und eine
`candidate`/`outcome`-Zeile (Verdikt, Grund, `calls`, `cache`, `duration_ms`,
Usage) danach, zum Schluss `summary`. Jede Zeile wird sofort geflusht. Bleibt
eine `start`-Zeile ohne Outcome stehen, hängt genau dieser Kandidat.

**Kompromiss:** „nur gleiche Revision“ heißt, nach jedem Commit werden die
wenigen blockierenden Findings neu widerlegt. Das ist gewollt: Sicherheit vor
Ersparnis, und die Menge ist klein.

## 9. Kosten

* Nur blockierende Kandidaten, in der Regel 1–4 pro Lauf.
* Ein Kandidat kostet 1–`refute_steps` Modellrunden mit kleinem Kontext, ein
  Loop pro Finding.
* Eigene Usage-Summe in `run.json` und `refutation.jsonl`; die CLI druckt eine
  Zeile „refute: N candidate(s), X refuted, K tokens, $C“.
* Harte Obergrenze `refute_max`; darüber wird nicht widerlegt (Finding bleibt
  blockierend).

## 10. Artefakte und Reporting

| Artefakt | Zusatz |
|---|---|
| `findings.scored.json` | `refutation` |
| `findings.jsonl` | `refuted`, `refutation_verdict`, `refutation_reason` |
| `refutation.jsonl` | append-only Live-Log: `start`, je Kandidat `candidate/start` und `candidate/outcome`, `summary`; nach jeder Zeile geflusht |
| `run.json` / `run-N/run.json` | `refutation`-Summary |
| `review.md` | Markierung „refuted by counter-check — <reason>“ mit Beleg, Priorität bleibt sichtbar |
| `results.sarif` | `properties.refutation`, `properties.refuted` |
| CLI | Marker und Kostenzeile |

Ein widerlegtes Finding bleibt sichtbar; es verschwindet nie aus dem Report. Die
Priorität bleibt P0/P1, es blockt nur nicht.

## 11. CLI

```
--refute <all|blocking|off>  Default all (jeder Fund wird geprüft)
--refute-model <MODEL>       Default: Review-Modell
--refute-max <N>             Default 50 Kandidaten pro Lauf
--refute-steps <N>           Default 100 Runden pro Kandidat
--refute-parallel <N>        Default 5 gleichzeitig
--refute-cache <FILE>        Default <output>/refute-cache.jsonl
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
5. **`unsure` blockt** – es gibt keinen Tie-Break-Aufruf.
6. **Evidenz zeigt auf gelöschte/verschobene Zeile** (Diff-Review): Validierung
   schlägt fehl ⇒ `unsure`.
7. **Modell widerspricht der Policy ohne Beleg** ⇒ `unsure`.
8. **Doppelte Kandidaten** (identischer Fingerprint) werden dedupliziert, bevor
   widerlegt wird.
9. **Cache-Treffer** liefert das alte Verdikt, aber nur bei identischer Revision
   und identischem Prompt/Schema/Modell.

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
* `refuted` mit gültiger Evidenz ⇒ Priorität bleibt, `blocks()` false.
* `refuted` mit ungültiger Evidenz ⇒ `unsure`, blockt.
* `stands` ⇒ blockt.
* Provider-Fehler/Budget ⇒ `unsure`, blockt.
* `--refute off` ⇒ keine Felder, Output byte-identisch zu heute.
* Cache: Treffer bei gleicher Revision/Prompt/Schema/Modell ⇒ kein
  Modellaufruf, gleiches Verdikt; andere Revision ⇒ Miss.
* Fehlgeschlagene/ungültige Läufe werden nicht gecacht.
* Schema- und Evidenz-Validierung des Refutation-Ergebnisses.
* Usage wird in `refutation.jsonl` und `run.json` summiert.

## 15. Getroffene Entscheidungen

1. **Default**: `--refute blocking` ist an; `--refute off` schaltet ab.
2. **Aktion**: Nicht-blockierend-Flag, Priorität bleibt erhalten (konsistent zum
   Agreement-Gate); kein Downgrade, kein Drop.
3. **Umfang**: P0 **und** P1.
4. **Granularität**: ein Loop pro Finding.
5. **Modell**: das Review-Modell (optional überschreibbar).
6. **Cache**: nur gleiche Revision, kein Wiederverwenden über Commits hinweg
   (§ 8).
7. **`unsure`**: blockt; kein dritter Tie-Break-Aufruf.
