# PROJECT — Suivi de projet tbx

> Dernière mise à jour : 2027-01-01 — Phase 3 consolidée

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
| 011 | 2027-01-01 | Enveloppe JSONL `{ok,data,warnings,errors}` | Sortie scriptable homogène sur tous les outils |
| 012 | 2027-01-01 | Crate `tbx-ai-core` séparée | Providers chat + embeddings réutilisables sans coupler tbx-core au réseau |
| 013 | 2027-01-01 | Wrappers externes pour cwebp et Whisper, avec fallback | Éviter les dépendances lourdes et garder le binaire léger |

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

### [x] Phase 2 — Premiers outils IA (S5–S7) — DONE

- [x] ai-core — abstraction providers (Ollama + OpenAI-compatible)
- [x] img rename-ai (STAR) — renommage SEO par contenu
- [x] img alt-text — alt + légende pour accessibilité/SEO
- [x] ocr — extraction de texte d'image

### [x] Phase 3 — Consolidation (S8–S10) — DONE

- [x] img optimize — web-ready tout-en-un (cwebp optionnel + repli sans perte)
- [x] pdf merge/split/compress (lopdf, aperçu/--apply, --overwrite)
- [x] audio transcribe (wrapper whisper-cli / whisper, aucun modèle embarqué)
- [x] search — recherche sémantique locale (embeddings SQLite, index/query/--answer)
- [x] serve — mini serveur HTTP local (Range, listing, SPA, CORS, logs JSONL)
- [x] download — téléchargement parallèle avec reprise Range
- [x] Shell completions (bash, zsh, fish, powershell, elvish)
- [x] Man pages auto-générées (top-level + sous-commandes)
- [x] Sortie --json uniformisée ({ok, data, warnings, errors})

### [ ] Phase 4 — Communauté

- [ ] Script tbx-new-tool (scaffold automatique)
- [ ] mdBook de docs + cookbook
- [ ] Labels GitHub : good first issue, new tool, ai, safety
- [ ] Système de remerciements / bounties contributeurs

### Backlog de recherche — commandes à prioriser

Recherche détaillée : [docs/COMMAND_RESEARCH.md](docs/COMMAND_RESEARCH.md).

Objectif : simplifier les tâches répétitives ou lourdes, y compris les cas rares
à forte valeur, avec l'IA quand elle apporte un gain vérifiable. Aucune commande
ci-dessous n'est implémentée à ce stade.

- [ ] `doc to-md` — PDF, Office, HTML, EPUB, e-mails → Markdown + JSON
- [ ] `ai extract` — schéma, preuves par champ, contrôles déterministes, `needs_review`
- [ ] `search` — adaptateurs PDF/Office/archives/Git/SQLite + hybride BM25/embeddings
- [ ] `ai prompt` / `ai chat` — socle générique, cache, sessions, mode local
- [ ] `doctor` / `ai check` — binaires, providers, modèles et capacités
- [ ] `checksum` — manifestes, vérification et audit d'intégrité
- [ ] `pdf` — extract, to-img, img-to-pdf, ocr, sanitize
- [ ] `img similar` — déduplication perceptuelle (dHash/pHash)
- [ ] `meeting` — transcription → résumé, chapitres, actions, SRT
- [ ] `archive` — extraction sûre, vérification, chiffrement optionnel
- [ ] `data query` / `data diff` / `data validate`
- [ ] `media fetch` / `web screenshot` / `web linkcheck`
- [ ] `schema` / `mcp` — découverte machine et accès agents
- [ ] `einvoice` — validation/export XRechnung, Peppol, Factur-X
- [ ] `batch` — file de travaux avec checkpoint et reprise

Le rapport complet contient le catalogue étendu (~70 commandes), les patterns
transverses, le séquencement proposé et les anti-objectifs.

---

## Catalogue d'outils (toutes les idées)

### Fichiers & Système

| Outil | Statut | Notes |
|---|---|---|
| hash | [x] | blake3 (sha256 à ajouter) |
| rename | [x] | regex, templates, numérotation, dry-run, --json, --full |
| dedupe | [x] | hash de contenu (blake3) ; perceptuel à ajouter via `img similar` |
| organize | (idea) | par extension / date / taille / EXIF |
| search-replace | (idea) | multi-fichiers, regex |
| biggest | (idea) | top N gros fichiers/dossiers |
| find | (idea) | alternative ergonomique à find |
| rm-safe | (idea) | suppression avec dry-run par défaut |
| search | [x] | sémantique local (SQLite + embeddings), index/query/--answer |
| archive | (idea) | extraction sécurisée zip/tar, aperçu/dry-run |
| checksum | (idea) | manifestes, vérification, audit d'intégrité |

### Images

| Outil | Statut | Notes |
|---|---|---|
| img resize | [x] | fit cover/contain/fill, --output, --apply, --json |
| img convert | (idea) | webp / avif |
| img compress | (idea) | qualité ajustable |
| img crop | (idea) | coordonnées ou centre |
| img rotate | (idea) | exif-aware |
| img strip-exif | (idea) | confidentialité |
| img optimize | [x] | web-ready : resize, EXIF, WebP/JPEG/PNG, qualité, --apply, --json |
| img contact-sheet | (idea) | grille de miniatures |
| img watermark | (idea) | filigrane en lot |
| img favicon | (idea) | jeu de favicons depuis une image source |
| img rename-ai | [x] | SEO par contenu, providers IA, --apply, --json |
| img alt-text | [x] | accessibilité + SEO, providers IA, --json |
| img tag-ai | (idea) | zero-shot (SigLIP) |
| img similar | (idea) | quasi-doublons perceptuels (dHash/pHash), complète dedupe |

### Texte & Données

| Outil | Statut | Notes |
|---|---|---|
| convert | [x] | json <-> yaml <-> csv <-> toml, stdin/stdout, --apply, --json |
| ocr | [x] | extraction de texte d'image via provider IA, --json |
| encode | (idea) | UTF-8 <-> Latin-1 |
| eol | (idea) | CRLF <-> LF |
| sort-lines | (idea) | |
| dedupe-lines | (idea) | |
| gen | (idea) | uuid, password, qr |
| data query | (idea) | SQL sur CSV/JSON/JSONL |
| data diff | (idea) | diff par clé |
| data validate | (idea) | JSON Schema / schéma CSV |

### Médias (FFmpeg)

| Outil | Statut | Notes |
|---|---|---|
| audio transcribe | [x] | wrapper whisper-cli / whisper, --engine, --output, --json |
| srt | (idea) | sous-titres : fusion, décalage, traduction IA |
| video compress | (idea) | presets web/archive |
| audio extract | (idea) | |
| video gif | (idea) | extrait -> GIF |
| audio normalize | (idea) | loudness |
| meeting | (idea) | transcription -> résumé, chapitres, actions, SRT |
| media fetch | (idea) | wrapper yt-dlp (vidéos, playlists, sous-titres) |
| video trim | (idea) | coupe par timestamp |
| video transcribe | (idea) | transcription directe d'une vidéo |

### PDF & Documents

| Outil | Statut | Notes |
|---|---|---|
| pdf merge | [x] | lopdf, aperçu/--apply, --overwrite |
| pdf split | [x] | <stem>-1.pdf, <stem>-2.pdf, … |
| pdf compress | [x] | recompression des flux, sans downsampling d'images |
| pdf-to-img | (idea) | |
| img-to-pdf | (idea) | |
| pdf form-fill | (idea) | via CSV/JSON |
| pdf ocr | (idea) | OCR de PDF scannés vers texte/Markdown |
| doc to-md | (idea) | PDF/DOCX/PPTX/XLSX/HTML/EPUB -> Markdown + JSON |
| pdf extract | (idea) | texte, images, métadonnées, plages de pages |
| pdf sanitize | (idea) | retrait métadonnées/JS/pièces jointes |
| einvoice | (idea) | validation/export XRechnung, Peppol, Factur-X |

### Réseau & Web

| Outil | Statut | Notes |
|---|---|---|
| serve | [x] | HTTP local, Range, listing, SPA, CORS, logs JSONL |
| download | [x] | parallèle + reprise Range |
| web-to-md | (idea) | URL -> Markdown propre, nettoyage IA optionnel |
| dns | (idea) | lookups |
| port-scan | (idea) | |
| web screenshot | (idea) | capture PNG/PDF via navigateur headless |
| web linkcheck | (idea) | liens, redirections, ancres |

### CLI & Documentation

| Outil | Statut | Notes |
|---|---|---|
| completions | [x] | bash, zsh, fish, powershell, elvish |
| man | [x] | pages auto-générées (top-level + sous-commandes) |
| doctor | (idea) | diagnostic binaires, providers, modèles, config |
| schema | (idea) | manifeste machine-readable des commandes |
| mcp | (idea) | serveur MCP local, allowlist |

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
| batch | (idea) | file de travaux, checkpoint, reprise |

### IA

| Outil | Statut | Notes |
|---|---|---|
| ai-core | [x] | providers Ollama + OpenAI-compatible, chat + embeddings |
| ai summarize | (idea) | transcripts, articles |
| ai translate | (idea) | md, srt (avec timing) |
| ai codegen | (idea) | description -> script testable |
| ai redact | (idea) | détection visages / documents sensibles |
| ai extract | (idea) | factures / reçus / PDF -> JSON ou CSV structuré |
| ai explain | (idea) | erreurs, logs ou code -> explication + suggestion |
| ai diff-review | (idea) | revue de diff avant commit |
| ai commit | (idea) | message de commit depuis le diff stagé |
| ai organize | (idea) | proposition de rangement par contenu, dry-run |
| ai prompt | (idea) | prompt générique (stdin/fichiers), schéma JSON, cache |
| ai chat | (idea) | conversation, sessions, fichiers, citations |
| ai check | (idea) | test provider/modèle + capacités (vision, embeddings) |

---

## Architecture

    tbx/
    ├── Cargo.toml                          # workspace
    ├── crates/
    │   ├── tbx-cli/                        # binaire tbx, dispatch
    │   ├── tbx-core/                       # Tool, Context, DryRun, Progress, JSONL
    │   ├── tbx-ai-core/                    # providers IA (chat + embeddings)
    │   └── tbx-tools/                      # un module par outil

Contrat de chaque outil :

1. #[derive(Args)] pour les arguments clap
2. struct XxxTool { pub args: XxxArgs }
3. impl Tool for XxxTool avec name, description, run
4. Enregistrement dans Cmd (dans tbx-cli/src/main.rs)
5. Test unitaire + fixture si pertinent
6. Sortie `--json` via `tbx_core::json_ok` / `json_error` (enveloppe uniforme)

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

## Pièges connus / à éviter

1. Ne pas sur-designer tbx-core avant 3 outils réels
2. Ne pas ajouter l'IA avant Phase 2
3. Ne pas introduire de plugins avant ~20 outils
4. Ne pas négliger le --dry-run (feature signature)
5. Ne pas dériver sur TUI/GUI tant que le CLI n'est pas solide
6. Toujours tester avec des noms de fichiers contenant espaces,
   accents, emojis — le quotidien réel quoi.
7. Les wrappers externes (cwebp, Whisper) restent optionnels et doivent
   échouer clairement s'ils manquent.
