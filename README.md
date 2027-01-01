# tbx

> Boîte à outils open-source en Rust pour les tâches répétitives.

`tbx` regroupe dans **un seul binaire** des outils que tu recodes sans
cesse : renommage en masse, dédoublonnage, redimensionnement d'images,
conversion de formats, et — à terme — des outils assistés par IA
(locale par défaut).

## Philosophie

- **Composable** — chaque outil lit stdin / écrit stdout, supporte --json
- **Sûr par défaut** — --dry-run sur toute action destructive
- **Local-first pour l'IA** — Ollama par défaut, API cloud en option
- **Un seul binaire** — pattern busybox : tbx NOM-OUTIL [args]

## Installation

    cargo install --git https://github.com/TisonAdrien/tbx

## Utilisation

Aide générale :

    tbx --help

Outils disponibles :

    tbx hello world
    tbx hash --algo blake3 ./Cargo.toml

Flags globaux (disponibles sur tous les outils) :

    tbx --dry-run rename ...
    tbx --json hash ./file.txt
    tbx -q hash ./file.txt

## Ajouter un outil

Voir CONTRIBUTING.md. En résumé :

1. Créer un fichier dans crates/tbx-tools/src/
2. Implémenter le trait Tool
3. Enregistrer dans Cmd (crates/tbx-cli/src/main.rs)

## Licence

MIT OR Apache-2.0 — voir LICENSE-MIT et LICENSE-APACHE.
