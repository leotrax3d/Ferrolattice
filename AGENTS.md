# Hinweise für Codex

## Vorgehen

- Lies vor Änderungen `CLAUDE.md` für Architektur und feste Projektentscheidungen sowie `Ferrolattice-Prompts.md` für den geplanten Funktionsumfang. Die Prompts geben die Reihenfolge vor. Prüfe den tatsächlichen Stand mit `git status`, `git log` und `git worktree list`.
- Delegiere als Orchestrator klar abgegrenzte Teilaufgaben an Subagenten in getrennten Git-Worktrees. Erhalte vorhandene Änderungen und kläre vorab, wer gemeinsame Schnittstellen bearbeitet. Führe Änderungen erst nach Review zusammen. Reaktiviere keine früheren Subagenten. Prüfe bei einer Übergabe zuerst auch nicht eingecheckte Änderungen, laufende Merges und den Stand der letzten Claude-Sitzung.
- Wähle Modell und Denkaufwand nach Aufgabe. Nutze für einfache Prüfungen kleine Modelle mit geringem Aufwand und für umfangreiche Programmierung in der Regel mittleren Aufwand. Reserviere stärkere Modelle für Architektur, schwierige Fehler oder Sicherheitsreviews. Gib neuen Agenten nur den benötigten Kontext mit.
- Halte Änderungen klein und passend zum jeweiligen Roadmap-Schritt. Ändere den festgelegten Stack oder Umfang nur nach Rückfrage.
- UI und Matrix-Backend kommunizieren ausschließlich über typisierte `Command`/`Event`-Nachrichten. Core bleibt frei von UI- und Slint-Abhängigkeiten.

## Projektregeln

- UI mit Slint und Software-Renderer. Matrix-Anbindung über `matrix-sdk`/`matrix-sdk-ui`, Tokio auf eigenem Backend-Thread.
- Alle sichtbaren UI-Texte müssen übersetzbar sein (`@tr()` und gettext Deutsch/Englisch). Verwende UI-Farb-Tokens aus `Theme`, keine fest codierten Farben.
- Keine `unwrap`, `expect` oder `panic!` im `ferrolattice-core`. Fehler explizit behandeln. Keine Nachrichteninhalte, Tokens oder Schlüssel protokollieren.
- Halte `clippy::pedantic` sauber und beachte das workspaceweite Verbot unsicheren Codes. Neue Abhängigkeiten hinsichtlich RAM und Binärgröße abwägen.
- `WA/` enthält vertrauliche Referenz-Screenshots. Niemals committen oder Namen, Nachrichten oder andere Inhalte daraus in Code, Mock-Daten oder Dokumentation übernehmen. Eigenständige Marke, Farben und Assets verwenden.

## Prüfen

Prüfe Rust-Änderungen wie in der CI und wiederhole die Prüfungen nach dem Zusammenführen.

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo clippy -p ferrolattice-core --all-targets --features mock --locked -- -D warnings
cargo test --workspace --locked
```

Die Matrix-Integrationstests sind standardmäßig ignoriert und benötigen einen lokalen Homeserver. Details stehen in `CLAUDE.md`. Passe Prüfungen an betroffene Crates und Änderungen an.

## Datenschutz

Behandle Chat-Inhalte, Zugangsdaten, Schlüssel und lokale Sitzungsdaten als vertraulich. Nutze ausschließlich synthetische Testdaten, halte Geheimnisse aus Logs und Commits heraus und greife nicht auf reale Konten oder Daten zu.
