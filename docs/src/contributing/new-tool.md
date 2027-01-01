# Ajouter un outil

Ce guide décrit le parcours complet pour ajouter une commande de premier niveau à
`tbx`. Pour une sous-commande imbriquée (`tbx famille action`), inspire-toi
d'une famille existante comme `img` ou `pdf` après avoir lu ce document.

## 1. Vérifier que l'outil n'existe pas

```bash
tbx --help
tbx schema | jq '.commands[] | {name, summary}'
```

Consulte aussi le [guide des outils](../tools/index.md) et
[la recherche de commandes](../reference/command-research.md). Si la commande
existe déjà, ou si des idées proches sont déjà cataloguées, précise ton besoin
dans l'issue correspondante plutôt que de repartir de zéro.

Pour une nouvelle commande, ouvre une issue avec le formulaire « Proposer un
outil ». Le label `new tool` est posé automatiquement ; un mainteneur peut
ensuite ajouter `good first issue`, `ai` ou `safety` selon le sujet.

## 2. Générer le squelette

Depuis la racine du dépôt :

```bash
scripts/tbx-new-tool word-count \
  --description "Compte les mots dans des fichiers"
```

Le nom doit être en *kebab-case* (`word-count`, `meta`, `pdf-merge`). Le script
convertit automatiquement le nom en module Rust (`word_count`) et en type
(`WordCount`).

Options disponibles :

| Option | Effet |
|---|---|
| `--description TEXTE` | Description d'une ligne utilisée dans l'aide, le module et la doc |
| `--root DIR` | Racine du dépôt, utile pour tester le script sur un fixture |
| `--no-docs` | Ne crée pas la page mdBook ni l'entrée `SUMMARY.md` |
| `-h`, `--help` | Affiche l'aide |

Le script refuse un nom invalide, un module ou une commande déjà enregistrée, et
tout fichier ou marqueur manquant. Il valide l'ensemble avant d'écrire : en cas
d'erreur, rien n'est modifié.

Fichiers générés ou mis à jour :

- `crates/tbx-tools/src/<module>.rs` : arguments clap, type outil, `impl Tool`,
  test de non-écriture ;
- `crates/tbx-tools/src/lib.rs` : déclaration `pub mod` insérée avant
  `// tbx-new-tool:modules` ;
- `crates/tbx-cli/src/main.rs` : import, variante `Cmd` et dispatch insérés
  avant les marqueurs `// tbx-new-tool:imports`,
  `// tbx-new-tool:variants` et `// tbx-new-tool:dispatch` ;
- `docs/src/tools/<module>.md` et une entrée dans `docs/src/SUMMARY.md`, avant
  `<!-- tbx-new-tool:tools -->`, sauf avec `--no-docs` ou si `docs/book.toml`
  est absent.

> **Important :** ne supprime pas les marqueurs `tbx-new-tool:*` et
> `<!-- tbx-new-tool:tools -->`. Ils permettent au scaffold de retrouver les
> points d'insertion. Les placer au bon endroit évite de casser le script pour
> les prochaines contributions.

## 3. Implémenter le comportement réel

Le module généré est volontairement minimal :

```rust
for path in &self.args.paths {
    let planned = ctx.dry_run || !self.args.apply;
    if planned {
        // aperçu : aucune écriture
        continue;
    }

    // TODO(tbx-new-tool): implémenter l'action réelle.
    anyhow::bail!("word-count: action not implemented yet");
}
```

Étapes conseillées :

1. **Définir les arguments** avec `#[derive(clap::Args)]` et documenter chaque
   option avec un commentaire `///` (il devient l'aide de `--help`).
2. **Construire le plan** avant d'écrire : lister les entrées, calculer les
   sorties et détecter les conflits. Sans `--apply` (ou avec `--dry-run`), ne
   rien modifier, ni fichier temporaire, ni dossier de sortie.
3. **Implémenter l'action** en respectant les garanties de sécurité : écriture
   atomique, refus d'écrasement silencieux, `--overwrite` explicite, `--yes`
   pour les suppressions.
4. **Émettre le JSON** avec `tbx_core::json_ok` et `tbx_core::json_error` : une
   ligne par événement (fichier, groupe, requête) dans l'enveloppe
   `{ok, data, warnings, errors}`.
5. **Aider le diagnostic** : messages clairs, `ctx.say` / `ctx.detail`, codes de
   sortie non nuls en cas d'échec.
6. **Tester** au minimum le cas nominal, le cas « aperçu sans `--apply` sans
   écriture » et un cas d'erreur (entrée absente, conflit, option invalide).
7. **Documenter** la page générée : usage, options, sécurité, limites connues,
   exemple JSONL. Ajoute si nécessaire la commande au tableau de
   `docs/src/tools/index.md` et une recette dans le cookbook.

Vérifie l'aide et le comportement :

```bash
cargo fmt --all
cargo test --workspace --all-targets
cargo run -- word-count --help
cargo run -- --json word-count example.txt
cargo run -- --dry-run word-count --apply example.txt
```

## 4. Compléter la documentation

La page générée contient un encadré rappelant qu'elle doit être complétée avant
la PR. Vérifie en particulier :

- l'exemple d'utilisation et chaque option réellement supportée ;
- le comportement sans `--apply` et avec `--dry-run` ;
- les limites et les dépendances externes éventuelles ;
- le format JSONL émis ;
- un lien vers la recette correspondante si tu en ajoutes une.

```bash
mdbook build docs
```

Le travail complet de documentation (pages, marqueurs, déploiement) est décrit
dans [Documentation, labels et CI](docs-labels.md).

## 5. Ouvrir la pull request

- Une PR pour un outil (ou une famille cohérente).
- Référence l'issue avec `Closes #N`.
- Remplis la checklist du template de PR, en particulier le contrat outil et
  les tests.
- Ajoute les labels utiles : `new tool` est déjà sur l'issue ; un mainteneur ou
  la configuration de chemins ajoute `ai` et `safety` selon la PR. Le label
  `documentation` est ajouté automatiquement si seuls des fichiers de doc sont
  modifiés.

Une fois la PR fusionnée, le workflow `Thanks` laisse un commentaire de
remerciement et le workflow `Contributors` met à jour `CONTRIBUTORS.md`.

## Bonnes pratiques spécifiques à tbx

- Les commandes ne passent jamais par un shell pour exécuter des traitements
  internes ; les entrées utilisateur ne sont pas interpolées dans une commande.
- Les chemins sont gérés avec `PathBuf`, sans supposer leur encodage.
- Les noms de fichiers avec espaces, accents et emojis font partie des cas de
  test normaux.
- Un binaire externe absent produit une erreur explicite, pas une panique.
- Une fonctionnalité IA doit rester optionnelle : le mode local est le défaut,
  et `--local-only` refuse toute URL non locale.
