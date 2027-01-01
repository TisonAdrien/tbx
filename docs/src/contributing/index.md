# Contribuer

Merci de vouloir contribuer à tbx ! Le projet est ouvert aux contributions de
toutes tailles : code, tests, documentation, cookbook, retours d'usage, idées ou
signalements. Il n'est pas nécessaire d'être expert Rust ou IA pour aider.

## En bref

1. Cherche une [issue ouverte](https://github.com/TisonAdrien/tbx/issues) ou
   ouvre-en une avec un des formulaires (outil, bug, bounty).
2. Pour les nouveaux outils, génère le squelette avec
   [`scripts/tbx-new-tool`](new-tool.md).
3. Développe et teste sur une branche dédiée.
4. Ouvre une pull request en remplissant le
   [template](https://github.com/TisonAdrien/tbx/blob/main/.github/pull_request_template.md).
5. La CI et une relecture valident la PR. Chaque PR fusionnée reçoit un
   remerciement automatique, et le contributeur rejoint
   [CONTRIBUTORS.md](https://github.com/TisonAdrien/tbx/blob/main/CONTRIBUTORS.md).

## Préparer l'environnement

```bash
git clone https://github.com/TisonAdrien/tbx
cd tbx
cargo test --workspace --all-targets
cargo run -- --help
```

Prérequis :

- Rust stable et Cargo ;
- Git ;
- Bash 3.2 ou plus récent pour les scripts de `scripts/` (macOS et Linux) ;
- mdBook 0.5.x uniquement pour construire la documentation :
  `cargo install mdbook --locked`.

Les binaires externes (Whisper, Tesseract, poppler, yt-dlp, Chromium, `age`,
`zstd`, `pandoc`…) sont optionnels. Un outil qui en dépend doit échouer avec un
message clair s'il manque, sans bloquer le reste de `tbx`.

Utile pendant le développement :

```bash
scripts/tbx-new-tool --help
scripts/test-new-tool.sh            # vérifie le scaffold sur un dépôt jetable
scripts/update-contributors --check # vérifie CONTRIBUTORS.md
scripts/update-contributors         # regénère CONTRIBUTORS.md
mdbook serve docs --open            # documentation locale
```

## Choisir une tâche

- **`good first issue`** — périmètre réduit, bien décrit, pour une première
  contribution.
- **`help wanted`** — le mainteneur accueille volontiers de l'aide.
- **`new tool`** — proposition ou implémentation d'une nouvelle commande.
- **`ai`** — le sujet touche aux providers ou aux modèles.
- **`safety`** — dry-run, permissions, entrées non fiables ou suppression.
- **`bounty`** — sujet éligible au programme de récompenses ; le périmètre et la
  récompense sont annoncés dans l'issue (voir
  [BOUNTIES.md](../community/bounties.md)).

Les labels `documentation`, `ai` et `safety` sont aussi ajoutés automatiquement
aux pull requests en fonction des fichiers modifiés. Les labels `good first
issue`, `bounty` et `new tool` sont posés ou confirmés par un mainteneur.

Avant un changement de fond (nouvelle commande, nouveau provider, modification
du contrat JSONL ou de la sécurité), ouvre d'abord une issue pour discuter du
besoin et de l'approche. Pour une correction ou une amélioration ciblée, une PR
directe est la bienvenue.

## Contrat commun des outils

Tous les outils doivent respecter les règles suivantes :

- **Aperçu par défaut** : sans `--apply`, une commande qui modifie des fichiers
  n'écrit rien. Le flag global `--dry-run` a toujours priorité.
- **Suppressions explicites** : `--apply --yes` est requis pour supprimer.
- **Pas d'écrasement silencieux** : un conflit est refusé sauf avec
  `--overwrite` lorsque l'outil le propose.
- **JSONL uniforme** : avec `--json`, chaque événement est enveloppé dans
  `{ok, data, warnings, errors}` via `tbx_core::json_ok` / `json_error`.
- **Messages** : `Context::say` pour la sortie normale, `Context::detail` pour
  les diagnostics, `anyhow::Context` pour des erreurs explicites.
- **IA locale par défaut** : Ollama par défaut, cloud sur opt-in explicite, et
  `--local-only` respecté.
- **Pas de dépendance lourde obligatoire** : les binaires externes restent
  optionnels et leurs erreurs sont compréhensibles.

Le scaffold génère déjà un aperçu fonctionnel et un test de non-écriture ;
remplace les `TODO` par le comportement réel, puis ajoute les tests des cas
nominaux et des cas d'erreur importants.

## Ajouter un outil

Le moyen le plus simple est le scaffold automatique :

```bash
scripts/tbx-new-tool word-count --description "Compte les mots dans des fichiers"
```

Il crée le module `crates/tbx-tools/src/<module>.rs`, l'enregistre dans
`tbx-tools` et dans la CLI, ajoute un test et, si mdBook est présent, une page
dans `docs/src/tools/` avec son entrée dans `SUMMARY.md`. Les options
`--root`, `--no-docs` et `--description` sont décrites dans le
[guide détaillé](new-tool.md).

Pour les sous-commandes imbriquées (par exemple `mon-outil sous-commande`), le
scaffold ne suffit pas : ajoute l'enregistrement dans la variante de commande
existante et suis le modèle d'une famille comme `pdf` ou `img`.

## Documentation

La documentation est un site mdBook dont les sources sont dans `docs/src/`.

```bash
mdbook serve docs --open
mdbook build docs
```

- Le guide des outils est dans `docs/src/tools/` ; ajoute une page et son
  entrée dans `SUMMARY.md` avant le marqueur `<!-- tbx-new-tool:tools -->`.
- Le cookbook est dans `docs/src/cookbook/` : chaque recette doit être
  copiable-collable et reproductible.
- La référence (flags globaux, JSONL, sécurité, MCP) est dans
  `docs/src/reference/` ; toute nouvelle option globale doit y être documentée.
- Les pages de communauté incluent `CONTRIBUTORS.md` et `BOUNTIES.md` à la
  racine ; ces deux fichiers restent la source de vérité.
- Le workflow [Docs](https://github.com/TisonAdrien/tbx/blob/main/.github/workflows/docs.yml)
  construit le livre à chaque PR, puis le déploie sur GitHub Pages depuis
  `main`. L'activation de GitHub Pages est décrite dans
  [Documentation, labels et CI](docs-labels.md).

## Tests et vérifications locales

Avant d'ouvrir une PR :

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --all-targets
scripts/test-new-tool.sh
scripts/update-contributors --check
mdbook build docs  # si tu as modifié la documentation
```

La CI GitHub Actions exécute les mêmes étapes (voir
[Documentation, labels et CI](docs-labels.md) pour le détail des workflows).
Sur Linux, les tests du scaffold et de `CONTRIBUTORS.md` sont également
exécutés.

## Pull request

- Une PR = un outil ou un changement ciblé, pour faciliter la relecture.
- Référence l'issue avec `Closes #N` quand elle existe.
- Remplis le template de PR, en particulier la partie sûreté et le contrat
  outil.
- Ajoute ou mets à jour les tests, l'aide `--help` et la documentation.
- N'inclus pas de secrets, de chemins privés ni de contenu confidentiel dans
  les exemples ou les captures.

Un mainteneur relit, la CI valide, puis la PR est fusionnée. En cas de doute,
commente l'issue ou la PR : poser une question tôt fait gagner du temps à tout
le monde.

## Reconnaissance et bounties

Chaque PR fusionnée reçoit un commentaire de remerciement automatique. Les
auteurs et co-auteurs (y compris les trailers `Co-authored-by`) sont listés dans
`CONTRIBUTORS.md`, regénéré par le workflow `Contributors`. Certains sujets
peuvent être éligibles au programme de bounties : consulte
[BOUNTIES.md](../community/bounties.md) et le label
[`bounty`](https://github.com/TisonAdrien/tbx/issues?q=label%3Abounty).

Merci de contribuer à tbx !
