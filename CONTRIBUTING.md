# Contribuer à tbx

Merci de vouloir contribuer ! Le projet accueille le code, les tests, la
documentation, les recettes du cookbook, les retours d'usage et les idées. La
version longue de ce guide est dans
[docs/src/contributing/index.md](docs/src/contributing/index.md) et sur le site
mdBook.

## Setup

```bash
git clone https://github.com/TisonAdrien/tbx
cd tbx
cargo test --workspace --all-targets
cargo run -- --help
```

Prérequis : Rust stable, Git, et Bash 3.2+ pour les scripts de `scripts/`.
mdBook 0.5.x n'est nécessaire que pour la documentation :

```bash
cargo install mdbook --locked
mdbook serve docs --open
```

Les binaires externes (Whisper, Tesseract, poppler, yt-dlp, Chromium, `age`,
`zstd`, `pandoc`…) restent optionnels : un outil qui en dépend doit échouer avec
un message explicite s'ils manquent.

Outils de développement :

```bash
scripts/tbx-new-tool --help
scripts/test-new-tool.sh            # test de fumée du scaffold
scripts/update-contributors --check # vérifie CONTRIBUTORS.md
mdbook build docs                   # vérifie la documentation
```

## Choisir une tâche

- `good first issue` : périmètre réduit pour une première contribution.
- `help wanted` : le mainteneur accueille volontiers de l'aide.
- `new tool` : proposition ou implémentation d'une commande.
- `ai` : providers, modèles et fonctionnalités IA.
- `safety` : dry-run, permissions, entrées non fiables, suppression.
- `bounty` : sujet éligible au programme de récompenses (voir
  [BOUNTIES.md](BOUNTIES.md)).

Les labels `documentation`, `ai` et `safety` sont ajoutés automatiquement aux
pull requests selon les fichiers modifiés. Les labels `good first issue`,
`new tool` et `bounty` sont confirmés par un mainteneur. Ouvre une issue avant
un changement de fond (nouvelle commande, nouveau provider, évolution du contrat
JSONL) ; une correction ciblée peut arriver directement en PR.

## Ajouter un outil

Le scaffold automatique s'occupe de l'enregistrement et de la documentation :

```bash
scripts/tbx-new-tool word-count --description "Compte les mots dans des fichiers"
```

Il crée `crates/tbx-tools/src/<module>.rs` avec les arguments clap, le type
outil, `impl Tool` et un test d'aperçu ; il ajoute le module dans
`crates/tbx-tools/src/lib.rs`, l'import, la variante `Cmd` et le dispatch dans
`crates/tbx-cli/src/main.rs`, puis la page `docs/src/tools/<module>.md` et son
entrée dans `SUMMARY.md` (sauf `--no-docs`).

Les points d'insertion sont matérialisés par des marqueurs à ne pas supprimer :

- `// tbx-new-tool:modules` dans `crates/tbx-tools/src/lib.rs` ;
- `// tbx-new-tool:imports`, `// tbx-new-tool:variants` et
  `// tbx-new-tool:dispatch` dans `crates/tbx-cli/src/main.rs` ;
- `<!-- tbx-new-tool:tools -->` dans `docs/src/SUMMARY.md`.

Après génération :

1. définir les arguments avec `#[derive(clap::Args)]` ;
2. implémenter `Tool::run` : construire le plan, puis n'écrire qu'avec
   `--apply` et hors `--dry-run` ;
3. émettre le JSONL avec `tbx_core::json_ok` / `json_error` ;
4. ajouter les tests nominal, aperçu sans écriture et cas d'erreur ;
5. compléter la page d'outil et éventuellement le cookbook.

Le détail et les exemples sont dans
[docs/src/contributing/new-tool.md](docs/src/contributing/new-tool.md). Pour une
sous-commande imbriquée (`tbx famille action`), inspire-toi de `img` ou `pdf` :
le scaffold ne gère que les commandes de premier niveau.

## Contrat commun (obligatoire)

- Sans `--apply`, aucune écriture ; `--dry-run` global a toujours priorité.
- Les suppressions exigent `--apply --yes`.
- Pas d'écrasement silencieux : conflit refusé sauf `--overwrite` explicite.
- Supporte `--json` via l'enveloppe `{ok, data, warnings, errors}` (JSONL).
- Utilise `Context::say` / `Context::detail` (pas `println!` direct) et
  `anyhow::Context` pour des erreurs explicites.
- Barre de progression via `tbx_core::progress_bar` quand c'est pertinent.
- IA locale par défaut (Ollama), cloud sur opt-in explicite, `--local-only`
  respecté.
- Pas de dépendance lourde obligatoire ; les binaires externes absents échouent
  clairement.
- Ne panique pas sur une entrée utilisateur : renvoie une erreur.
- Teste aussi les noms de fichiers avec espaces, accents et emojis.

## Documentation

Les sources sont dans `docs/src/`, la table des matières dans
`docs/src/SUMMARY.md`. Le guide détaillé est dans
[docs/src/contributing/docs-labels.md](docs/src/contributing/docs-labels.md).

- Guide des outils : `docs/src/tools/` ;
- référence : `docs/src/reference/` ;
- cookbook : `docs/src/cookbook/` ;
- pages de communauté : elles incluent `CONTRIBUTORS.md` et `BOUNTIES.md`, qui
  restent la source de vérité.

Après modification :

```bash
mdbook build docs
```

Le workflow `Docs` construit le livre pour chaque PR et le déploie sur GitHub
Pages depuis `main` (activation des Pages : Settings → Pages → Source : GitHub
Actions).

## Tests et pull request

Avant d'ouvrir une PR :

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --all-targets
scripts/test-new-tool.sh
scripts/update-contributors --check
mdbook build docs  # si la documentation change
```

- Une PR = un outil ou un changement ciblé, pour faciliter la relecture.
- Référence l'issue avec `Closes #N` quand elle existe.
- Remplis `.github/pull_request_template.md`, notamment la checklist sûreté et
  contrat outil.
- Ajoute ou mets à jour les tests, l'aide `--help` et la documentation.
- N'inclus pas de secrets, de chemins privés ni de contenu confidentiel.

La CI exécute fmt, clippy et les tests sur Linux, macOS et Windows ; sur Ubuntu
elle lance aussi le test du scaffold et la vérification de `CONTRIBUTORS.md`.
Un mainteneur relit la PR avant fusion. Les questions sont bienvenues.

## Reconnaissance et bounties

Chaque PR fusionnée reçoit un commentaire de remerciement automatique via le
workflow `Thanks`. Les auteurs et co-auteurs (`Co-authored-by`) sont listés dans
`CONTRIBUTORS.md`, regénéré par le workflow `Contributors`. Le programme de
bounties, ses critères et ses récompenses sont décrits dans
[BOUNTIES.md](BOUNTIES.md) (label
[`bounty`](https://github.com/TisonAdrien/tbx/issues?q=label%3Abounty)).
