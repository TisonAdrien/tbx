# Documentation, labels et CI

Cette page s'adresse aux personnes qui touchent à la documentation, aux labels
ou aux workflows. Elle décrit comment le site est construit, quels labels
existent et ce que fait chaque workflow.

## Documentation mdBook

Le site est un livre mdBook :

- configuration : `docs/book.toml` ;
- table des matières : `docs/src/SUMMARY.md` ;
- pages : `docs/src/` ;
- sortie locale : `docs/book/` (ignorée par Git).

Commandes utiles :

```bash
mdbook serve docs --open   # aperçu local avec rechargement
mdbook build docs          # construit docs/book/
```

Le workflow `Docs` installe mdBook 0.5.4 sur Ubuntu, construit le livre pour
les pull requests et les pushes sur `main`, puis déploie `docs/book` sur GitHub
Pages depuis `main`. Pour activer le déploiement sur le dépôt GitHub :

1. ouvrir **Settings → Pages** ;
2. choisir **Source : GitHub Actions** ;
3. pousser sur `main` ou lancer le workflow `Docs` manuellement.

L'URL publiée est <https://tisonadrien.github.io/tbx/>. Une fois les Pages
activées, le déploiement n'a plus besoin d'être déclenché manuellement.

### Ajouter ou modifier une page

1. Créer le fichier Markdown dans `docs/src/` (par exemple
   `docs/src/cookbook/documents.md`).
2. L'ajouter à `docs/src/SUMMARY.md` dans la bonne section.
3. Pour un nouvel outil, préférer `scripts/tbx-new-tool`, qui ajoute aussi la
   page et l'entrée avant le marqueur `<!-- tbx-new-tool:tools -->` :

   ```markdown
   <!-- tbx-new-tool:tools -->
   ```

4. Vérifier localement avec `mdbook build docs`.

Les pages `community/contributors.md` et `community/bounties.md` incluent les
fichiers racine `CONTRIBUTORS.md` et `BOUNTIES.md` avec la directive
d'inclusion mdBook (`{{#include}}`). Ces fichiers restent la source de vérité ;
ne recopie pas leur contenu dans la page.

### Marqueurs à préserver

Le scaffold et la documentation s'appuient sur des marqueurs exacts :

| Fichier | Marqueur |
|---|---|
| `crates/tbx-tools/src/lib.rs` | `// tbx-new-tool:modules` |
| `crates/tbx-cli/src/main.rs` | `// tbx-new-tool:imports` |
| `crates/tbx-cli/src/main.rs` | `// tbx-new-tool:variants` |
| `crates/tbx-cli/src/main.rs` | `// tbx-new-tool:dispatch` |
| `docs/src/SUMMARY.md` | `<!-- tbx-new-tool:tools -->` |

## Labels GitHub

Les labels sont créés et mis à jour depuis `.github/labels.yml` par le workflow
`Labels` (action `EndBug/label-sync`). `delete-other-labels` vaut `false` : les
labels ajoutés à la main sur GitHub ne sont pas supprimés.

| Label | Usage |
|---|---|
| `good first issue` | Tâche bien délimitée pour une première contribution |
| `new tool` | Proposition ou implémentation d'une commande |
| `ai` | Providers, modèles, prompts ou fonctionnalités IA |
| `safety` | Dry-run, permissions, entrées non fiables, suppression |
| `bounty` | Sujet éligible au programme de récompenses |
| `documentation` | Guide, cookbook, README, référence |
| `bug` | Comportement incorrect |
| `enhancement` | Amélioration d'un outil ou d'un parcours |
| `help wanted` | Besoin d'aide, mainteneur disponible |
| `needs review` | En attente de relecture ou de validation |

### Qui pose quel label ?

- `.github/labeler.yml` ajoute `documentation`, `ai` et `safety` aux pull
  requests en fonction des chemins modifiés (workflow `PR path labels`).
- Les templates d'issue posent `new tool` pour une proposition d'outil et `bug`
  pour un bug.
- `good first issue`, `bounty` et `help wanted` sont ajoutés par un mainteneur
  après qualification. Un simple template ne suffit pas à ouvrir un bounty :
  le label et le périmètre doivent être confirmés dans l'issue.
- `needs review` signale une PR ou une issue qui attend une relecture.

Les filtres utiles :

- <https://github.com/TisonAdrien/tbx/issues?q=label%3A%22good+first+issue%22>
- <https://github.com/TisonAdrien/tbx/issues?q=label%3A%22new+tool%22>
- <https://github.com/TisonAdrien/tbx/pulls?q=label%3Aai>
- <https://github.com/TisonAdrien/tbx/issues?q=label%3Abounty>

## Workflows GitHub Actions

| Workflow | Déclencheur | Rôle |
|---|---|---|
| `CI` | pull requests, push sur `main` | fmt, clippy, tests (Linux/macOS/Windows) ; sur Ubuntu : test du scaffold et `CONTRIBUTORS.md` |
| `Docs` | changements docs/README/contributeurs/bounties, `workflow_dispatch` | construit mdBook ; déploie sur GitHub Pages depuis `main` |
| `Contributors` | push sur `main`, `workflow_dispatch` | regénère `CONTRIBUTORS.md` et le committe si nécessaire |
| `Thanks` | PR fermée et fusionnée (`pull_request_target`) | commente un remerciement, sans doublon |
| `Labels` | push sur `main` quand `.github/labels.yml` change, `workflow_dispatch` | synchronise les labels |
| `PR path labels` | ouverture/mise à jour d'une PR | ajoute `documentation`, `ai`, `safety` selon les fichiers |

`CI` utilise `fetch-depth: 0` pour que `scripts/update-contributors` voie tout
l'historique. Les pulls requests venant de forks ne reçoivent pas de secret
supplémentaire : seuls les permissions par défaut définies par les workflows
(et `GITHUB_TOKEN`) sont utilisées.

### Mettre à jour les contributeurs

```bash
scripts/update-contributors          # regénère CONTRIBUTORS.md
scripts/update-contributors --check  # échoue si le fichier est obsolète
```

Le script lit les auteurs et les trailers `Co-authored-by`, normalise via
`.mailmap` et exclut les bots. Le workflow `Contributors` committe la mise à
jour sous l'identité `github-actions[bot]`. En cas de conflit sur une PR, les
mainteneurs fusionnent `main` et relancent le script localement.

## Issues et pull requests

- Formulaires d'issue : `.github/ISSUE_TEMPLATE/new-tool.yml`,
  `bug.yml` et `bounty.yml`.
- Template de PR : `.github/pull_request_template.md`.
- Pour une vulnérabilité, ne pas ouvrir d'issue publique : utiliser le
  signalement privé GitHub ou contacter un mainteneur avant divulgation.

Les PR fusionnées reçoivent un commentaire de remerciement du workflow
`Thanks`. Les contributions et bounties sont décrits dans
[BOUNTIES.md](../community/bounties.md), et les contributeurs dans
[CONTRIBUTORS.md](../community/contributors.md).
