# Konzept: Übereinstimmungs-Gate („Quorum“) für blockierende Findings

Status: umgesetzt. Dieses Dokument hält die getroffenen Entscheidungen fest.

## 1. Ausgangslage

`errwise review` führt mit `--runs N` mehrere unabhängige Reviews aus, vereinigt
ihre Findings und dedupliziert sie (`src/review/multi.rs`). Die
Blocking-Entscheidung fällt danach allein über die Priorität:

```
blocking = priority in fail_on  und  (nicht baseline_aware oder new/changed)
```

`ScoredReport::blocks` (`src/model.rs:377`) prüft genau das. Für jede
Priorität in `--fail-on` (Default `P0,P1`) blockiert ein Finding, sobald es in
der Union **irgendeines** Laufs auftaucht.

Das Problem ist in `docs/agentic-vs-baseline.md` (Abschnitt „The blocking set:
what `--runs 3` actually stabilises“) vermessen: Das Gate feuert zuverlässig,
aber **der Grund wiederholt sich nicht**. In der Kampagne waren 9 von 10
blockierenden Ankern Einzeltreffer in einem von fünf Läufen. Ein `--runs 3`-Gate
blockiert also regelmäßig einen PR wegen eines Findings, das kein anderer Lauf
desselben Codes produziert hat.

Ziel dieser Änderung: **Ein P0/P1-Finding blockiert nur, wenn die Läufe
übereinstimmen.** Alles darunter bleibt sichtbar, wird aber als Hinweis
(advisory) statt als Block gemeldet.

## 2. Normative Regel

> Ein Finding blockiert genau dann, wenn es
> 1. eine Priorität aus `--fail-on` trägt (Default `P0,P1`),
> 2. die Baseline-Bedingung erfüllt (`--baseline-aware` ⇒ nur `new`/`changed`),
> 3. und in **mehr als 50 %** der abgeschlossenen Läufe berichtet wurde.

Formal mit `seen` = Anzahl Läufe, die das Finding berichtet haben, und
`total` = Anzahl erfolgreich abgeschlossener Läufe:

```
quorum(seen, total)  ⇔  seen * 2 > total
```

Das ist eine **strikte Mehrheit**. `seen == total/2` (bei geradem `total`) ist
**kein** Quorum. `required` für die Anzeige ist `total / 2 + 1`:

| `total` | 1 | 2 | 3 | 4 | 5 | 6 |
|---|---|---|---|---|---|---|
| `required` (blockt ab) | 1 | 2 | 2 | 3 | 3 | 4 |
| Beispiel blockiert | 1/1 | 2/2 | 2/3, 3/3 | 3/4, 4/4 | 3/5 … | 4/6 … |
| Beispiel Hinweis | – | 1/2 | 1/3 | 1–2/4 | 1–2/5 | 1–3/6 |

Nicht-Quorum-Findings bleiben im Report, behalten ihre **deterministische
Priorität** und werden als **Hinweis** markiert. Die Produktaussage „Findings
can vary. Priorities don’t.“ bleibt damit wahr: Das Gate ändert keine
Priorität, es ändert nur die Blocking-Entscheidung.

`unverified` (P2-unverified aus `policy.rs`) ist bereits P2 und damit außerhalb
von `--fail-on`; es ändert sich nichts.

## 3. Begriffsdefinitionen

* **Lauf** = ein erfolgreich abgeschlossener innerer Review (`ReviewOutcome`
  mit `run.status == "ok"`). Fehlgeschlagene Läufe tragen keine Findings bei
  und zählen nicht in den Nenner (siehe § 7.1).
* **Finding erscheint in Lauf r** = das gemergte Finding hat ein
  Cluster-Mitglied aus Lauf r; das ist genau die vorhandene
  `runs_seen`-Zählung aus `merged_runs` (`src/review/multi.rs:863`).
* **Quorum** = `seen * 2 > total`.
* **Hinweis / advisory** = Finding mit Priorität in `--fail-on`, das das
  Quorum nicht erreicht. Es blockiert nicht, wird aber gemeldet.

## 4. Datenmodell

Die Agreement-Information ist **kein Rohfinding-Attribut** (sie gehört nicht in
`ReviewInput`/`Finding`), sondern ein Gate-Attribut des Scoring-Ergebnisses. Sie
muss in `ScoredFinding` wandern, weil Renderer und `blocks()` sie sehen müssen.

### 4.1 `src/model.rs`

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Agreement {
    /// Läufe, die dieses Finding berichtet haben.
    pub runs_seen: usize,
    /// Erfolgreich abgeschlossene Läufe (Nenner).
    pub runs_total: usize,
    /// `runs_total / 2 + 1`; für Anzeige und Tests.
    pub required: usize,
    /// `runs_seen * 2 > runs_total`.
    pub quorum: bool,
}
```

`ScoredFinding` bekommt:

```rust
/// Nur im Multi-Run-Modus gesetzt. `None` heißt Einzellauf oder
/// Nach-Scoring und verhält sich wie bisher (blockt).
#[serde(default, skip_serializing_if = "Option::is_none")]
pub agreement: Option<Agreement>,
```

`#[serde(default)]` hält bereits geschriebene `findings.scored.json` lesbar.
Die drei Konstruktionsstellen in `policy.rs` (Z. 364, 393, 417) und die
Testhilfe `gym.rs:715` setzen `agreement: None`.

### 4.2 `blocks()`

Die Signatur bleibt unverändert; die Quorum-Prüfung wird ergänzt:

```rust
pub fn blocks(&self, fail_on: &[Priority], baseline_aware: bool) -> bool {
    self.findings.iter().any(|f| {
        fail_on.contains(&f.priority)
            && (!baseline_aware
                || matches!(f.baseline_status, BaselineStatus::New | BaselineStatus::Changed))
            && f.agreement.as_ref().map_or(true, |a| a.quorum)
    })
}
```

Damit ist der bestehende Pfad ohne Agreement bitgenau wie heute. Betroffen sind
nur Multi-Run-Reports, die zuvor annotiert wurden.

### 4.3 `MultiRunReport` (`src/review/multi.rs`)

Neue Felder für Diagnose und Reproduzierbarkeit:

```rust
pub agreement: AgreementSummary, // { rule, threshold, runs_completed, required,
                                 //   blocking, advisory }
```

`blocking` bleibt das quorum-bewusste Ergebnis. `runs_blocking` (Anzahl Läufe,
die für sich blockiert hätten) bleibt als Diagnose erhalten.

## 5. Integration in den Ablauf (`multi.rs`)

`build_union` liefert `runs_seen` bereits als drittes Rückgabeelement
(`BTreeMap<Fingerprint, BTreeSet<RunIndex>>`). Es fehlt nur die Annotation:

```rust
let mut report = policy.score(&union_input);   // unverändert
annotate_agreement(&mut report, &run_runs, runs_total); // NEU
// baseline / blocks / Artefakte unverändert
let blocking = report.blocks(&options.review.fail_on, options.review.baseline_aware);
```

```rust
fn annotate_agreement(
    report: &mut ScoredReport,
    runs_seen: &BTreeMap<String, BTreeSet<usize>>,
    runs_total: usize,
) {
    let required = runs_total / 2 + 1;
    for finding in &mut report.findings {
        let seen = runs_seen.get(&finding.fingerprint).map_or(0, BTreeSet::len);
        finding.agreement = Some(Agreement {
            runs_seen: seen,
            runs_total,
            required,
            quorum: seen * 2 > runs_total,
        });
    }
}
```

Der Lookup ist über `Finding::fingerprint()` (`path:pattern:start-end`)
eindeutig, weil `merged_runs` unter genau diesem Schlüssel einsortiert.

**Robustheitsfix:** `merged_runs` überschreibt heute bei gleichem Fingerprint
(possible bei `--dedup off`, wenn zwei Läufe dasselbe Finding liefern) den
früheren Eintrag. Stattdessen die Run-Mengen vereinigen, sonst hängt die
Agreement vom Zufall ab.

`--runs 1` läuft nie durch `MultiReviewer`, sondern durch `Reviewer::run`
(`src/main.rs:472`) → `agreement = None` → 1/1-Semantik, unverändert.

## 6. Berichterstattung

### `findings.scored.json`
Enthält pro Finding das `agreement`-Objekt (durch Serde automatisch).

### `findings.jsonl`
`runs_seen`/`runs_total` existieren bereits (`write_union_artifacts`). Ergänzen:
`required`, `quorum`, `advisory` (`priority in fail_on && !quorum`).

### `run.json` (MultiRunReport)
`agreement`-Summary (§ 4.3). `blocking`/`exit_code` bleiben quorum-bewusst.

### `review.md`
* Kopfzeile ergänzt: „N blocking · M advisory“.
* Findings behalten ihre Prioritätsgruppe; Hinweise werden inline markiert:
  `Agreement: 1/3 runs (required 2) — **advisory, not blocking**`.
* Optional eigener Abschnitt „Advisory (not blocking)“ am Ende. Empfehlung:
  inline markieren, Gruppen nicht umsortieren.

### `results.sarif`
* `properties.agreement = { runs_seen, runs_total, required, quorum }`,
  `properties.advisory = true/false`.
* `level` für advisory P0/P1 auf `"warning"` setzen (statt `"error"`), damit
  Code-Scanning/IDE die Anzeige nicht strenger führt als das Gate.

### Exit-Code
`1` nur bei echtem quorum-erfülltem Block; nur Hinweise ⇒ `0`. Ein separater
Code für „nur Hinweise“ wurde verworfen.

## 7. Randfälle

### 7.1 Fehlgeschlagene Läufe
Nenner = `runs_completed` (konsistent mit dem vorhandenen `runs_total` im
JSONL). Restrisiko: Bei 2 von 3 fehlgeschlagenen Läufen blockiert ein Finding
mit 1/1. Empfehlung:
* Nenner bleibt `runs_completed`,
* `run.json` warnt bei `runs_failed > 0`,
* optional das Gate bei `runs_completed < 2` deaktivieren (dann greift die
  Einzellauf-Semantik, also ebenfalls blockieren). Beide Varianten sind
  identisch im Ergebnis; die Warnung ist der eigentliche Nutzen.

Alternative (verworfen): Nenner = `runs_requested`; fehlgeschlagene
Läufe zählen als „nicht gesehen“. Dann blockiert 1/3 nicht mehr. Nachteil: Ein
technischer Fehler verwässert die Agreement.

### 7.2 `--dedup off` und `--dedup exact`
* `off`: jede Beobachtung ist ein eigener Cluster ⇒ `runs_seen = 1` ⇒ **jedes**
  P0/P1 wird Hinweis. Das Gate ist in diesem Modus faktisch aus.
* `exact`: merged nur identische `path:pattern:range`; gedriftete Zeilen
  bleiben getrennt ⇒ Agreement wird **unterschätzt**.

Empfehlung: Das Gate setzt einen deduplizierten Union-Modus (`llm` oder
`exact`) voraus. Bei `off` das Gate deaktivieren und warnen; bei `exact`
dokumentieren, dass es konservativ ist. Ein `unsure`-Verdikt zählt **für das
Agreement** als „gemeinsam gesehen“, ohne zu mergen (siehe § 7.7).

### 7.3 Baseline
Orthogonal: Ein `known`/`accepted`/`false_positive` P0 blockiert weiterhin nie;
ein `new` P0 ohne Quorum ist Hinweis. Reihenfolge im Code: score → annotate →
baseline → blocks.

### 7.4 `--fail-on` breiter als P0,P1
Die Regel gilt für **jede** Priorität in `--fail-on`. Wer `P2` in `--fail-on`
aufnimmt, macht auch P2 quorum-pflichtig. Default (`P0,P1`) entspricht der
Anforderung.

### 7.5 `score`-Subcommand und Gym
Beide erzeugen `ScoredReport` ohne Agreement (`None`) → unverändert. Das ist
gewollt: Dort gibt es keine Läufe. Dokumentieren.

### 7.6 `--runs 2`
Quorum = 2/2, also Einstimmigkeit. Das ist streng, aber korrekt nach „>50 %“.
Hinweis in der Doku; `--runs 3` bleibt der Default.

### 7.7 `unsure`-Verdikte

Für das *Merging* bleibt `unsure` bewusst keine Kante: ein falscher Merge
versteckt ein Finding, ein verpasster Merge fügt nur eines hinzu. Für das
*Agreement* zählt `unsure` dagegen als „gemeinsam gesehen“, ohne die Findings
zu verschmelzen. Dafür wird eine zweite Union-Find-Menge über `same` **und**
`unsure`-Kanten gebildet (`agreement_runs`); jedes gemergte Finding erbt die
Läufe seines Agreement-Clusters. Das entkoppelt das Gate von der konservativen
Dedup-Qualität, ohne die Union zu verändern.

## 8. Getroffene Entscheidungen

1. **Nenner bei Fehlläufen**: `runs_completed`, konsistent mit dem vorhandenen
   `runs_total`. `run.json` warnt bei `runs_failed > 0`.
2. **`--dedup off`**: Gate deaktiviert, `run.json` trägt
   `agreement.rule = "disabled"` und einen Grund; stderr warnt.
3. **`unsure`-Dedup-Verdikte**: zählen ab sofort für das Agreement (§ 7.7).
4. **SARIF-Level** für advisory P0/P1: `warning`, plus `properties.advisory`
   und `properties.agreement`.
5. **Exit-Code**: nur Hinweise ⇒ `0`, kein separater Code.
6. **Konfigurierbarkeit**: hartes `>50 %`, kein Schalter.

## 9. Testplan

Unit / Integration (`src/review/multi.rs`, `tests/`):

* 3 Läufe, Finding in 2/3 → `agreement.quorum == true`, `report.blocks()` true.
* 3 Läufe, Finding in 1/3 → `quorum == false`, `blocks()` false, Finding bleibt
  im Report und ist als advisory markiert.
* 2 Läufe, 1/2 → kein Block; 2/2 → Block.
* 4 Läufe, 2/4 → kein Block (Grenze!), 3/4 → Block.
* 1 Lauf → `agreement == None`, Verhalten wie bisher.
* Ein fehlgeschlagener Lauf: 1/1 aus dem verbleibenden Lauf (je Entscheidung
  § 8.1) und `runs_failed == 1`.
* Baseline-aware + Quorum kombiniert (`known` P0 blockt nie).
* `--fail-on P0` ignoriert P1-Findings unverändert.
* Artefakte: `findings.jsonl` enthält `quorum`/`required`/`advisory`;
  `review.md` markiert Hinweise; SARIF-Property gesetzt.
* `merged_runs`-Kollision bei `--dedup off`: Run-Mengen werden vereinigt.

## 10. Dokumentation

* `README.md`, Abschnitt „Repeated runs and deduplication“: Gate und
  Hinweis-Begriff erklären, Tabelle aus § 2.
* `docs/agentic-vs-baseline.md`: Die dort offene Frage („a required check that
  blocks on `P0,P1` will sometimes block a PR for a finding no other run
  produced“) ist mit dieser Änderung beantwortet — Querverweis ergänzen.
* Release Notes / `CHANGELOG`, falls vorhanden: Verhaltensänderung
  hervorheben (kann den Exit-Code von 1 auf 0 senken).
