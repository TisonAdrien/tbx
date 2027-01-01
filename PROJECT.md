# PROJECT — Suivi de projet tbx

> Dernière mise à jour : 2027-01-01 — Phase 4 communauté livrée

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

### [x] Phase 4 — Communauté — DONE

- [x] Script `tbx-new-tool` (scaffold automatique + test de fumée)
- [x] mdBook de docs + cookbook (`docs/src/`, workflow `Docs`, GitHub Pages)
- [x] Labels GitHub : `good first issue`, `new tool`, `ai`, `safety`, `bounty`
- [x] Système de remerciements / bounties contributeurs
  (`thanks.yml`, `CONTRIBUTORS.md`, `BOUNTIES.md`)
- [x] Templates d'issue et de pull request

### [x] Phase 5 — Commandes prioritaires de la recherche — DONE

Les quinze familles ci-dessous sont livrées avec tests, aide intégrée et
exemples dans le README :

- [x] `doc to-md` — PDF, Office, HTML, EPUB, e-mails → Markdown + JSON
- [x] `ai extract` — schéma, preuves par champ, contrôles déterministes, `needs_review`
- [x] `search` — adaptateurs PDF/Office/archives/Git/SQLite + hybride BM25/embeddings
- [x] `ai prompt` / `ai chat` — socle générique, cache, sessions, mode local
- [x] `doctor` / `ai check` — binaires, providers, modèles et capacités
- [x] `checksum` — manifestes, vérification et audit d'intégrité
- [x] `pdf` — extract, to-img, img-to-pdf, ocr, sanitize
- [x] `img similar` — déduplication perceptuelle (dHash/pHash)
- [x] `meeting` — transcription → résumé, chapitres, actions, SRT
- [x] `archive` — extraction sûre, vérification, chiffrement optionnel
- [x] `data query` / `data diff` / `data validate`
- [x] `media fetch` / `web screenshot` / `web linkcheck`
- [x] `schema` / `mcp` — découverte machine et accès agents
- [x] `einvoice` — validation/export XRechnung, Peppol, Factur-X
- [x] `batch` — file de travaux avec checkpoint et reprise

### Backlog de recherche — commandes à prioriser

Recherche détaillée :
[docs/src/reference/command-research.md](docs/src/reference/command-research.md).

Objectif : simplifier les tâches répétitives ou lourdes, y compris les cas rares
à forte valeur, avec l'IA quand elle apporte un gain vérifiable. Les commandes
de la Phase 5 sont implémentées ; les autres restent dans le catalogue ci-dessous.

- [x] `doc to-md` — PDF, Office, HTML, EPUB, e-mails → Markdown + JSON
- [x] `ai extract` — schéma, preuves par champ, contrôles déterministes, `needs_review`
- [x] `search` — adaptateurs PDF/Office/archives/Git/SQLite + hybride BM25/embeddings
- [x] `ai prompt` / `ai chat` — socle générique, cache, sessions, mode local
- [x] `doctor` / `ai check` — binaires, providers, modèles et capacités
- [x] `checksum` — manifestes, vérification et audit d'intégrité
- [x] `pdf` — extract, to-img, img-to-pdf, ocr, sanitize
- [x] `img similar` — déduplication perceptuelle (dHash/pHash)
- [x] `meeting` — transcription → résumé, chapitres, actions, SRT
- [x] `archive` — extraction sûre, vérification, chiffrement optionnel
- [x] `data query` / `data diff` / `data validate`
- [x] `media fetch` / `web screenshot` / `web linkcheck`
- [x] `schema` / `mcp` — découverte machine et accès agents
- [x] `einvoice` — validation/export XRechnung, Peppol, Factur-X
- [x] `batch` — file de travaux avec checkpoint et reprise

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
| search | [x] | local SQLite, adaptateurs PDF/Office/archives/Git/SQLite, hybride BM25/embeddings, --answer |
| archive | [x] | création/extraction sûre zip/tar, vérification, chiffrement age optionnel |
| checksum | [x] | manifestes blake3/sha256, vérification et audit d'intégrité |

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
| img similar | [x] | quasi-doublons perceptuels dHash/pHash, distance de Hamming, déplacement optionnel |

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
| data query | [x] | SQL en lecture seule sur CSV/TSV/JSON/JSONL (SQLite en mémoire) |
| data diff | [x] | diff par clé simple/composite ou par position |
| data validate | [x] | sous-ensemble JSON Schema déterministe, $ref locaux |

### Médias (FFmpeg)

| Outil | Statut | Notes |
|---|---|---|
| audio transcribe | [x] | wrapper whisper-cli / whisper, --engine, --output, --json |
| srt | (idea) | sous-titres : fusion, décalage, traduction IA |
| video compress | (idea) | presets web/archive |
| audio extract | (idea) | |
| video gif | (idea) | extrait -> GIF |
| audio normalize | (idea) | loudness |
| meeting | [x] | transcription Whisper -> résumé, chapitres, actions, SRT, checkpoint/reprise |
| media fetch | [x] | wrapper yt-dlp (vidéos, audio, sous-titres), aperçu sans --apply |
| video trim | (idea) | coupe par timestamp |
| video transcribe | (idea) | transcription directe d'une vidéo |

### PDF & Documents

| Outil | Statut | Notes |
|---|---|---|
| pdf merge | [x] | lopdf, aperçu/--apply, --overwrite |
| pdf split | [x] | <stem>-1.pdf, <stem>-2.pdf, … |
| pdf compress | [x] | recompression des flux, sans downsampling d'images |
| pdf to-img | [x] | rasterisation via pdftoppm/mutool, aperçu/--apply |
| pdf img-to-pdf | [x] | une image par page, page auto/a4/letter, alias `img-to-pdf` |
| pdf form-fill | (idea) | via CSV/JSON |
| pdf ocr | [x] | OCR de PDF scannés vers PDF indexable (ocrmypdf/tesseract) |
| doc to-md | [x] | PDF/Office/HTML/EPUB/e-mails -> Markdown + JSON, moteurs natifs et externes |
| pdf extract | [x] | texte, images, métadonnées, plages de pages; tables non embarquées |
| pdf sanitize | [x] | retrait métadonnées/JS/pièces jointes |
| einvoice | [x] | validation UBL/CII et export XRechnung, Peppol, Factur-X (XML CII) |

### Réseau & Web

| Outil | Statut | Notes |
|---|---|---|
| serve | [x] | HTTP local, Range, listing, SPA, CORS, logs JSONL |
| download | [x] | parallèle + reprise Range |
| web-to-md | (idea) | URL -> Markdown propre, nettoyage IA optionnel |
| dns | (idea) | lookups |
| port-scan | (idea) | |
| web screenshot | [x] | capture PNG/PDF via Chromium headless; Playwright pour full-page/selector |
| web linkcheck | [x] | statuts HTTP et ancres, sortie non nulle si lien cassé |

### CLI & Documentation

| Outil | Statut | Notes |
|---|---|---|
| completions | [x] | bash, zsh, fish, powershell, elvish |
| man | [x] | pages auto-générées (top-level + sous-commandes) |
| doctor | [x] | diagnostic binaires, providers, modèles, config, index locaux |
| schema | [x] | manifeste machine-readable des commandes |
| mcp | [x] | serveur MCP local stdio, allowlist, readonly, timeout |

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
| batch | [x] | file JSONL, parallélisme, retries/timeout, checkpoint atomique, reprise |

### IA

| Outil | Statut | Notes |
|---|---|---|
| ai-core | [x] | providers Ollama + OpenAI-compatible, chat + embeddings |
| ai summarize | (idea) | transcripts, articles |
| ai translate | (idea) | md, srt (avec timing) |
| ai codegen | (idea) | description -> script testable |
| ai redact | (idea) | détection visages / documents sensibles |
| ai extract | [x] | schéma/preset, preuves par champ, contrôles déterministes, needs_review |
| ai explain | (idea) | erreurs, logs ou code -> explication + suggestion |
| ai diff-review | (idea) | revue de diff avant commit |
| ai commit | (idea) | message de commit depuis le diff stagé |
| ai organize | (idea) | proposition de rangement par contenu, dry-run |
| ai prompt | [x] | prompt générique (stdin/fichiers), schéma JSON, cache, print-request |
| ai chat | [x] | conversation, sessions locales, fichiers, reprise |
| ai check | [x] | test provider/modèle + capacités chat/image/embeddings/tools |

---

## Architecture

    tbx/
    ├── Cargo.toml                          # workspace
    ├── docs/                               # site mdBook (guide, référence, cookbook)
    ├── scripts/                            # tbx-new-tool, contributeurs, tests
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
- `scripts/test-new-tool.sh` et `scripts/update-contributors --check` sur Linux
- workflow `Docs` : `mdbook build docs`, déploiement GitHub Pages depuis `main`
- workflows `Contributors`, `Thanks`, `Labels` et `PR path labels`

## Communauté

- `CONTRIBUTING.md` : setup, contrat commun, tests, pull requests.
- `BOUNTIES.md` : remerciements, périmètre et récompenses des bounties.
- `CONTRIBUTORS.md` : généré depuis l'historique Git (auteurs et
  `Co-authored-by`), workflow `Contributors`.
- `.github/ISSUE_TEMPLATE/` : propositions d'outil, bugs et bounties.
- `.github/pull_request_template.md` : checklist outil, sûreté et docs.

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
