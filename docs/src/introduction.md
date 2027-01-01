# tbx — boîte à outils en ligne de commande

`tbx` regroupe dans **un seul binaire** Rust les outils qu'on réécrit sans cesse :
renommage en masse, dédoublonnage, images, conversion de données, PDF, audio,
recherche locale, serveur HTTP — avec une couche **IA optionnelle**, locale par
défaut.

```bash
tbx hash ./Cargo.toml
tbx rename --replace 'photo-$0' *.jpg
tbx img optimize -o ./web --apply photos/
tbx doc to-md report.pdf
tbx search index -r notes/
```

## Les quatre promesses

- **Composable** — chaque outil lit stdin / écrit stdout, supporte `--json` et
  produit une enveloppe JSONL uniforme.
- **Sûr par défaut** — les écritures demandent `--apply`, les suppressions
  demandent en plus `--yes`, et `--dry-run` a toujours priorité.
- **Local-first pour l'IA** — Ollama est le provider par défaut ; une API cloud
  ne s'active qu'avec un flag ou une variable d'environnement explicite.
- **Un seul binaire** — pattern busybox : `tbx <outil> [options]`.

## Comment lire cette documentation

| Section | Contenu |
|---|---|
| **Premiers pas** | Installation, premier essai, garanties de sécurité |
| **Guide des outils** | Une page par famille d'outils, avec exemples |
| **Référence** | Flags globaux, format JSONL, sûreté, découverte machine |
| **Cookbook** | Recettes prêtes à copier-coller pour des tâches réelles |
| **Contribuer** | Ajouter un outil, documenter, labels et CI |
| **Communauté** | Contributeurs et programme de bounties |

Le code source et le suivi de projet vivent dans
[TisonAdrien/tbx](https://github.com/TisonAdrien/tbx).

## Construire la documentation localement

```bash
cargo install mdbook --locked
mdbook serve docs --open
```

Le site est généré dans `docs/book/` par `mdbook build docs`.
