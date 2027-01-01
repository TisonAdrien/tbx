# PROJECT — Suivi de projet tbx

> Dernière mise à jour : à compléter à chaque release

## Vision

Une boîte à outils open-source en Rust, **binaire unique**, pour toutes
les tâches répétitives ou pénibles du quotidien — fichiers, images,
texte, médias — avec une couche **IA optionnelle** (locale par défaut,
cloud en opt-in).

## Légende des statuts

- [x] Terminé / livré
- [~] En cours
- [ ] Planifié
- (idea) Idée / backlog
- (x) Rejeté / abandonné

## Décisions prises (ADR léger)

| # | Date | Décision | Raison |
|---|---|---|---|
| 001 | 2026-XX-XX | Nom du binaire : tbx | Court, mémorisable, pas de conflit |
| 002 | 2026-XX-XX | Monolithe > plugins | Jusqu'à ~20 outils, plus simple à maintenir |
| 003 | 2026-XX-XX | --dry-run sur toute action destructive | Confiance utilisateur, feature signature |
| 004 | 2026-XX-XX | Local-first pour l'IA (Ollama) | Vie privée + gratuit + offline |
| 005 | 2026-XX-XX | --json uniforme sur tous les outils | Scriptabilité, composition |
| 006 | 2026-XX-XX | Workspace Cargo : cli/core/tools | Séparation claire des responsabilités |
| 007 | 2026-XX-XX | Trait Tool avec Context partagé | Contrat commun + tests isolés |
| 008 | 2026-XX-XX | Un outil = une PR | Facilite la review et l'historique |
| 009 | 2026-XX-XX | blake3 par défaut pour les hashes | Plus rapide, moderne, pas de collision connue |
| 010 | 2026-XX-XX | Pas de TUI/GUI avant que le CLI soit solide | Priorité à la valeur réelle |

## Roadmap par phases

### [x] Phase 0 — Fondations (S1) — DONE

- [x] Workspace Cargo (tbx-cli, tbx-core, tbx-tools)
- [x] CLI clap avec flags globaux --dry-run, -q, -v, --json
- [x] Trait Tool, Context, DryRun, Progress
- [x] Outils démo : hello (fictif) et hash (réel, blake3)
- [x] Test unitaire pour hash
- [x] CI GitHub Actions (Linux / macOS / Windows)
- [x] README.md + CONTRIBUTING.md + PROJECT.md

### [x] Phase 1 — MVP utile (S2–S4) — DONE

- [x] rename — bulk rename (regex + templates + numérotation + --apply + --json)
- [x] dedupe — détection doublons (hash + perceptuel images)
- [x] img resize — redimensionnement en lot
- [x] convert — json <-> yaml <-> csv <-> toml
- [x] hash — déjà livré en Phase 0

### [ ] Phase 2 — Premiers outils IA (S5–S7)

- [ ] ai-core — abstraction providers (Ollama + OpenAI-compatible)
- [ ] img rename-ai (STAR) — renommage SEO par contenu
- [ ] img alt-text — alt + légende pour accessibilité/SEO
- [ ] ocr — extraction de texte d'image

### [ ] Phase 3 — Consolidation (S8–S10)

- [ ] img optimize — web-ready tout-en-un
- [ ] pdf merge/split/compress
- [ ] audio transcribe (Whisper local)
- [ ] search — recherche sémantique locale (embeddings SQLite)
- [ ] serve — mini serveur HTTP local
- [ ] download — téléchargement parallèle avec reprise
- [ ] Shell completions (bash, zsh, fish, powershell)
- [ ] Man pages auto-générées
- [ ] Sortie --json uniformisée ({ok, data, warnings, errors})

### [ ] Phase 4 — Communauté

- [ ] Script tbx-new-tool (scaffold automatique)
- [ ] mdBook de docs + cookbook
- [ ] Labels GitHub : good first issue, new tool, ai, safety
- [ ] Système de remerciements / bounties contributeurs

---

## Catalogue d'outils (toutes les idées)

### Fichiers & Système

| Outil | Statut | Notes |
|---|---|---|
| hash | [x] | blake3 (sha256 à ajouter) |
| rename | [x] | regex, templates, numérotation, dry-run, --json, --full |
| dedupe | [x] | hash + perceptuel pour images |
| organize | (idea) | par extension / date / taille / EXIF |
| search-replace | (idea) | multi-fichiers, regex |
| biggest | (idea) | top N gros fichiers/dossiers |
| find | (idea) | alternative ergonomique à find |
| rm-safe | (idea) | suppression avec dry-run par défaut |

### Images

| Outil | Statut | Notes |
|---|---|---|
| img resize | [x] | fit cover/contain/fill, --output, --apply, --json |
| img convert | (idea) | webp / avif |
| img compress | (idea) | qualité ajustable |
| img crop | (idea) | coordonnées ou centre |
| img rotate | (idea) | exif-aware |
| img strip-exif | (idea) | confidentialité |
| img optimize | (idea) | web-ready tout-en-un |
| img contact-sheet | (idea) | grille de miniatures |
| img rename-ai | (idea, STAR) | SEO par contenu |
| img alt-text | (idea) | accessibilité + SEO |
| img tag-ai | (idea) | zero-shot (SigLIP) |

### Texte & Données

| Outil | Statut | Notes |
|---|---|---|
| convert | [x] | json <-> yaml <-> csv <-> toml, stdin/stdout, --apply, --json |
| encode | (idea) | UTF-8 <-> Latin-1 |
| eol | (idea) | CRLF <-> LF |
| sort-lines | (idea) | |
| dedupe-lines | (idea) | |
| gen | (idea) | uuid, password, qr |

### Médias (FFmpeg)

| Outil | Statut | Notes |
|---|---|---|
| audio transcribe | (idea) | Whisper local |
| video compress | (idea) | presets web/archive |
| audio extract | (idea) | |
| video gif | (idea) | extrait -> GIF |
| audio normalize | (idea) | loudness |

### PDF & Documents

| Outil | Statut | Notes |
|---|---|---|
| pdf merge | (idea) | |
| pdf split | (idea) | |
| pdf compress | (idea) | |
| pdf-to-img | (idea) | |
| img-to-pdf | (idea) | |
| pdf form-fill | (idea) | via CSV/JSON |

### Réseau & Web

| Outil | Statut | Notes |
|---|---|---|
| serve | (idea) | HTTP local |
| download | (idea) | parallèle + reprise |
| dns | (idea) | lookups |
| port-scan | (idea) | |

### Sécurité & Chiffrement

| Outil | Statut | Notes |
|---|---|---|
| encrypt | (idea) | AES-256 batch |
| secrets-scan | (idea) | détection clés API dans le code |
| ssh-keygen | (idea) | |
| self-signed | (idea) | certificats dev |
| redact | (idea) | anonymisation docs |

### Automatisation

| Outil | Statut | Notes |
|---|---|---|
| watch | (idea) | déclencheur sur arrivée fichier |
| parallel | (idea) | exécution parallèle de commandes |
| pipeline | (idea) | chaînage interactif |

### IA (au-delà de Phase 2)

| Outil | Statut | Notes |
|---|---|---|
| ai summarize | (idea) | transcripts, articles |
| ai translate | (idea) | md, srt (avec timing) |
| ai search | (idea) | sémantique local (SQLite + embeddings) |
| ai codegen | (idea) | description -> script testable |
| ai redact | (idea) | détection visages / documents sensibles |

---

## Architecture

    tbx/
    ├── Cargo.toml                          # workspace
    ├── crates/
    │   ├── tbx-cli/                        # binaire tbx, dispatch
    │   ├── tbx-core/                       # Tool, Context, DryRun, Progress
    │   └── tbx-tools/                      # un module par outil

Contrat de chaque outil :

1. #[derive(Args)] pour les arguments clap
2. struct XxxTool { pub args: XxxArgs }
3. impl Tool for XxxTool avec name, description, run
4. Enregistrement dans Cmd (dans tbx-cli/src/main.rs)
5. Test unitaire + fixture si pertinent

## Tests & CI

- cargo test --workspace
- cargo clippy --workspace --all-targets -- -D warnings
- cargo fmt --all -- --check
- CI sur Linux / macOS / Windows

## Métriques de succès par phase

| Phase | Critère de sortie |
|---|---|
| 0 [x] | CI verte sur 3 OS, tbx --help propre |
| 1 | toi tu utilises tbx au moins 3x/semaine |
| 2 | 1 démo publique, 5+ stars GitHub |
| 3 | 1 contributeur externe a mergé une PR |
| 4 | 10+ outils, releases régulières, docs en ligne |

## Inspirations

- ripgrep (https://github.com/BurntSushi/ripgrep) — CLI Rust de référence
- fd (https://github.com/sharkdp/fd) — ergonomie
- bat (https://github.com/sharkdp/bat) — UX terminal
- hyperfine (https://github.com/sharkdp/hyperfine) — benchmarks
- busybox (https://busybox.net/) — pattern multi-outils
- pueue (https://github.com/Nukesor/pueue) — orchestration tâches

## Pièges connus / à éviter

1. Ne pas sur-designer tbx-core avant 3 outils réels
2. Ne pas ajouter l'IA avant Phase 2
3. Ne pas introduire de plugins avant ~20 outils
4. Ne pas négliger le --dry-run (feature signature)
5. Ne pas dériver sur TUI/GUI tant que le CLI n'est pas solide
6. Toujours tester avec des noms de fichiers contenant espaces,
   accents, emojis — le quotidien réel quoi.
