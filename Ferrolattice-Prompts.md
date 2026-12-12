# Ferrolattice – Prompts für Claude Code

Matrix-Client in reinem Rust für Windows + Linux, mit WhatsApp-ähnlichem Layout.
Die Prompts der Reihe nach in Claude Code einfügen. Mit dem nächsten Prompt erst weitermachen, wenn der aktuelle Schritt kompiliert und getestet ist.

**Feste Entscheidungen**
- UI: **Slint** (rein Rust, kein Web-UI, kein Tauri), Software-/Skia-Renderer für wenig RAM
- Matrix: **matrix-sdk** (offizielles Rust-SDK) + `matrix-sdk-ui` (RoomListService, Timeline), SQLite-Store
- Async: tokio, eigener Backend-Thread, Kommunikation mit der UI über Channels
- Sprachen: Deutsch + Englisch (Slint `@tr()` + gettext)
- Design: Layout wie WhatsApp Desktop, aber eigene Identität; Farbschema im Wizard wählbar; Hell/Dunkel folgt dem System
- Lizenz: Open Source (Vorschlag: GPL-3.0 oder MIT/Apache-2.0)
- Pakete: Windows .exe/.msi, Flatpak, AppImage, AUR, .deb

---

## Prompt 0 – CLAUDE.md und Projektgerüst

```
Wir bauen „Ferrolattice“, einen leichtgewichtigen Open-Source-Matrix-Client in reinem Rust für Windows und Linux. Das Layout ist an WhatsApp Desktop angelehnt (links Chatliste, rechts Chatverlauf mit Sprechblasen), hat aber eigene Farben und eine eigene Identität.

Tech-Stack (nicht ändern ohne Rückfrage):
- UI: Slint (.slint-Dateien), kein Web-UI, kein Tauri, kein Electron
- Matrix: matrix-sdk + matrix-sdk-ui (RoomListService, Timeline API), SQLite-Store mit Verschlüsselung (Passphrase im OS-Keyring über die Crate `keyring`)
- Runtime: tokio. Matrix-Logik läuft in einem Backend-Modul; UI und Backend sprechen nur über typisierte Commands/Events (mpsc-Channels) miteinander. Die UI wird per slint::invoke_from_event_loop aktualisiert.
- i18n: Deutsch + Englisch über Slints @tr() und gettext (.po-Dateien)
- Ziel: wenig RAM (< 150 MB im Leerlauf), schneller Start, kleine Binary

Aufgabe:
1. Lege ein Cargo-Workspace an: crates/ferrolattice-app (Binary, UI), crates/ferrolattice-core (Matrix-Backend, kein UI-Code), crates/ferrolattice-theme (Farbschemata).
2. Schreibe eine CLAUDE.md mit Architektur, Regeln (kein unwrap im Backend, Fehler mit thiserror/anyhow, clippy pedantic sauber, Tests für core), Build-Befehlen für Windows und Linux.
3. Richte GitHub Actions ein: cargo fmt, clippy, test auf ubuntu-latest und windows-latest.
4. Ein leeres Slint-Fenster mit dem Titel „Ferrolattice“, das auf beiden Plattformen startet.
Zeig mir am Ende die Ordnerstruktur und wie ich es starte.
```

## Prompt 1 – Design-System und Farbschemata

```
Baue in ferrolattice-theme und in einer globals.slint ein Design-System:
- Ein Slint-Global `Theme` mit semantischen Tokens: background, surface, sidebar, bubble-outgoing, bubble-incoming, text-primary, text-secondary, accent, accent-text, divider, unread-badge, chat-wallpaper-pattern.
- 6 vordefinierte Farbschemata (z. B. Rost/Kupfer, Petrol, Violett, Blau, Waldgrün, Graphit), jeweils in einer hellen und einer dunklen Variante. Lege die Schemata als TOML-Dateien ab, damit die Community eigene beitragen kann.
- Hell/Dunkel folgt standardmäßig dem System (Windows-Registry bzw. XDG-Portal/`dark-light`-Crate). Die Einstellung lässt sich überschreiben: System / Hell / Dunkel.
- Typografie: Inter oder eine ähnliche freie Schrift, eingebettet. Abstände in einem 4-px-Raster, abgerundete Sprechblasen (Radius 8–10) mit kleinem „Schwänzchen“.
- Ein dezentes, eigenes Hintergrundmuster für den Chatbereich (Gitter-/Kristallmotiv passend zum Namen; nicht das WhatsApp-Muster nachbauen).
- Ein Theme-Wechsel zur Laufzeit ohne Neustart.
Baue eine kleine Demo-Seite, die alle Tokens anzeigt, damit ich die Schemata vergleichen kann.
```

## Prompt 2 – Hauptlayout (noch mit Fake-Daten)

```
Baue das Hauptlayout in Slint, zunächst mit Mock-Daten aus ferrolattice-core (Feature-Flag `mock`):
- Links (verstellbare Breite, 300–480 px): Kopfzeile mit eigenem Avatar und Menü, Suchfeld, Filter-Chips (Alle / Ungelesen / Gruppen / Direkt), virtualisierte Chatliste (ListView) mit Avatar, Name, letzter Nachricht, Uhrzeit, Ungelesen-Badge, Stumm-Symbol.
- Rechts: Chat-Kopfzeile (Avatar, Name, Online/Mitglieder, Suchen, Menü), Nachrichtenverlauf mit Sprechblasen (ausgehend rechts in bubble-outgoing, eingehend links), Datumstrennern, Gruppierung aufeinanderfolgender Nachrichten, Zeitstempel und Häkchen-Status (gesendet / zugestellt / gelesen) in der Blase.
- Eingabeleiste unten: Emoji-Button, Anhang-Button, mehrzeiliges Textfeld (Enter sendet, Shift+Enter neue Zeile), Senden-/Mikrofon-Button.
- Leerer Zustand rechts, wenn kein Chat gewählt ist (Logo + kurzer Text).
- Ab einer Fensterbreite unter 700 px: nur eine Spalte mit Zurück-Button.
Achte auf flüssiges Scrollen bei 10.000 Mock-Nachrichten.
```

## Prompt 3 – Matrix-Anbindung: Login, Sync, Chatliste, Text

```
Ersetze die Mock-Daten durch echte Matrix-Daten in ferrolattice-core:
- Login mit Homeserver-Discovery (.well-known), Passwort-Login und OIDC/SSO (Browser öffnen, Redirect über localhost-Listener). Die Session wird im SQLite-Store gespeichert; das Store-Passwort liegt im OS-Keyring.
- Sliding Sync über den RoomListService von matrix-sdk-ui, Fallback auf normalen Sync.
- Chatliste aus dem RoomListService mit Sortierung nach letzter Aktivität, Ungelesen-Zählern, Einladungen (Annehmen/Ablehnen).
- Timeline über die Timeline API: Nachrichten laden, rückwärts paginieren beim Hochscrollen, Text senden (lokales Echo, Senden fehlgeschlagen → erneut versuchen), Markdown-Formatierung, Lesebestätigungen und Tippindikator.
- Avatare asynchron laden und auf der Festplatte zwischenspeichern.
- Logout und „Sitzung entfernen“.
Schreibe Integrationstests gegen einen lokalen Conduit/Synapse-Container (docker compose im Repo).
```

## Prompt 4 – Ende-zu-Ende-Verschlüsselung

```
Implementiere E2EE vollständig mit matrix-sdk:
- Verschlüsselte Räume senden und empfangen (Megolm/Olm sind im SDK enthalten).
- Cross-Signing einrichten, eigene neue Sitzung verifizieren (per Emoji-Vergleich und per Wiederherstellungsschlüssel).
- Andere Nutzer verifizieren (Emoji-SAS), Verifizierungsstatus als Schild am Avatar.
- Schlüssel-Backup (Secure Backup / Recovery Key): einrichten, wiederherstellen, Recovery-Key anzeigen und als Datei speichern.
- „Nachricht kann nicht entschlüsselt werden“ verständlich anzeigen, mit Erklärung und Option zum Verifizieren.
- Geräteliste in den Einstellungen mit Umbenennen und Abmelden.
Alles auf Deutsch und Englisch, mit verständlichen Texten für Nicht-Techniker.
```

## Prompt 5 – Medien, Dateien, Reaktionen, Antworten

```
Erweitere die Timeline:
- Bilder: Vorschaubilder (Thumbnails) in der Blase, Klick öffnet eine Vollbildansicht mit Zoom. Bilder per Drag & Drop, aus der Zwischenablage (Strg+V) und über den Anhang-Button senden, mit Vorschau-Dialog und Bildunterschrift. Verschlüsselte Medien korrekt ent- und verschlüsseln.
- Videos: Vorschaubild + Öffnen im System-Player (kein eigener Videoplayer, um leicht zu bleiben).
- Sprachnachrichten: Aufnahme mit cpal, Kodierung als Opus/Ogg, Senden mit Wellenform (MSC3245); Wiedergabe mit Wellenform, Fortschritt und Geschwindigkeit 1×/1,5×/2×.
- Dateien: Karte mit Symbol, Name, Größe, Download mit Fortschritt, „Im Ordner zeigen“.
- Reaktionen: Hover-Leiste mit häufigen Emojis + Emoji-Picker (eigene, leichte Implementierung mit eingebetteten Emoji-Daten), Reaktionen unter der Blase mit Zähler.
- Antworten (mit Zitat der Originalnachricht, Klick springt hin), Bearbeiten (Hinweis „bearbeitet“), Löschen (Redaction), Weiterleiten, Kopieren.
- Kontextmenü per Rechtsklick und Wischen/Hover-Pfeil wie bei WhatsApp.
```

## Prompt 6 – Einrichtungs-Wizard beim ersten Start

```
Baue einen Wizard, der beim ersten Start erscheint (und später über die Einstellungen erneut geöffnet werden kann):
1. Willkommen + Sprache (Deutsch/Englisch, vorausgewählt nach Systemsprache)
2. Homeserver wählen (matrix.org vorausgefüllt, eigenes Feld mit Live-Prüfung) + Login oder Registrierung
3. Farbschema wählen: Kacheln mit Live-Vorschau eines Mini-Chats; dazu Hell / Dunkel / System
4. Sicherheit: Diese Sitzung verifizieren oder Schlüssel-Backup einrichten; Recovery-Key anzeigen mit „Ich habe ihn gespeichert“-Bestätigung
5. Benachrichtigungen (an/aus, Ton, Vorschau des Inhalts ja/nein) und Autostart mit dem System (minimiert im Tray)
6. Fertig-Seite
Jeder Schritt hat Zurück/Weiter, Fortschrittspunkte oben und lässt sich (außer dem Login) überspringen.
```

## Prompt 7 – Tray, Benachrichtigungen, Autostart

```
Systemintegration:
- Tray-Symbol (Crate `tray-icon`) mit Ungelesen-Zähler im Symbol, Menü: Öffnen, Nicht stören, Beenden. Schließen des Fensters minimiert in den Tray (einstellbar).
- Native Benachrichtigungen: Windows Toast (winrt), Linux über org.freedesktop.Notifications bzw. das XDG-Portal (Flatpak-kompatibel), mit Absender, Avatar, Text (optional verborgen), Klick öffnet den Chat. Inline-Antwort, wo die Plattform es kann.
- Benachrichtigungsregeln aus Matrix-Push-Rules übernehmen; pro Chat stummschalten.
- Autostart: Windows über die Run-Registry, Linux über ~/.config/autostart bzw. das XDG-Background-Portal unter Flatpak.
- Single-Instance: ein zweiter Start bringt das bestehende Fenster nach vorne.
```

## Prompt 8 – Spaces und Threads

```
- Spaces: schmale Leiste ganz links (wie Discord/Element) mit Space-Avataren; „Alle Chats“ oben. Auswahl filtert die Chatliste. Verschachtelte Spaces als aufklappbare Gruppen. Space-Räume beitreten.
- Threads: In der Blase „N Antworten“ anzeigen; Klick öffnet ein Thread-Panel rechts neben dem Chat. Thread-Liste pro Raum, Ungelesen-Markierung für Threads.
```

## Prompt 9 – Sprach- und Videoanrufe

```
Plane und implementiere Anrufe schrittweise. Erst ein Design-Dokument schreiben und mir zeigen, bevor Code entsteht:
- Ziel: MatrixRTC / Element Call-kompatibel (LiveKit-SFU) für 1:1- und Gruppenanrufe, rein in Rust (livekit-rust-sdk, webrtc). Kein eingebetteter Browser.
- Phase 1: 1:1-Sprachanruf mit Klingeln, Annehmen/Ablehnen, Stummschalten, Geräteauswahl.
- Phase 2: Video (Kamera über nokhwa), Bildschirmfreigabe.
- Phase 3: Gruppenanrufe.
Bewerte Binary-Größe und RAM-Verbrauch jeder Abhängigkeit; Anrufe als Cargo-Feature `calls`, damit es auch eine Version ohne Anrufe gibt.
```

## Prompt 10 – Pakete und Release

```
Richte Releases ein (GitHub Actions, ausgelöst durch einen Tag v*):
- Windows: .msi über cargo-wix und portable .exe; optional Code-Signing-Platzhalter.
- Linux: AppImage, .deb (cargo-deb), Flatpak-Manifest (org.ferrolattice.Ferrolattice o. ä., mit Portals statt breiter Rechte), PKGBUILD für das AUR (ferrolattice und ferrolattice-bin).
- Release-Profil: lto = "fat", codegen-units = 1, strip = true, opt-level = 3; Binary-Größe im CI-Log ausgeben.
- AppStream-Metadaten, .desktop-Datei, Icons in allen Größen.
- README (Deutsch + Englisch) mit Screenshots, Bauanleitung, Mitmachen-Abschnitt, CONTRIBUTING.md, Issue-Vorlagen.
```

## Prompt 11 – Abschluss-Review

```
Mach einen gründlichen Review des ganzen Projekts:
- Sicherheit: Speicherung von Tokens/Schlüsseln, Medien-Cache (verschlüsselt?), Logs ohne Nachrichteninhalte.
- Performance: RAM im Leerlauf mit 200 Räumen messen, Startzeit, Scrollen in großen Räumen; Engpässe beheben.
- Barrierefreiheit: Tastaturnavigation (Strg+K Schnellsuche, Strg+Tab Chatwechsel, Esc), Kontraste aller Farbschemata (WCAG AA), Screenreader-Labels in Slint.
- Vollständigkeit der Übersetzungen.
Liste gefundene Probleme nach Schwere sortiert und behebe die kritischen.
```

---

### Name
**Ferrolattice** – *ferrum* (Eisen → Rust) + *lattice* (Gitter → Matrix). Kurzform für Befehle und App-ID: `ferrolattice`, mögliches Logo: ein rost-/kupferfarbenes Kristallgitter.
