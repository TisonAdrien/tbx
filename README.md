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

## Outils disponibles

### `hello` — outil de démonstration

    tbx hello
    tbx hello Ada

### `hash` — empreintes de fichiers (blake3)

    tbx hash ./Cargo.toml
    tbx hash --json ./Cargo.toml
    tbx hash --no-path ./Cargo.toml

### `rename` — renommage en masse

    tbx rename --replace 'photo-$0' *.jpg
    tbx rename --regex 'IMG_(\d+)' --replace 'photo-$1' *.jpg
    tbx rename --replace 'photo-{num}' --number *.jpg
    tbx rename --replace 'x-$0' --apply *.jpg

`--regex`, `--replace`, `--number` et `--full` (extension incluse) sont
disponibles. Sans `--apply`, seul un aperçu est affiché ; `--json` produit
du JSONL.

### `dedupe` — doublons par contenu (blake3)

    tbx dedupe downloads/
    tbx dedupe -r --min-size 1M photos/
    tbx dedupe --ext jpg,png -r photos/
    tbx dedupe --move-to ./dupes --apply -r photos/
    tbx dedupe --delete --yes --apply -r photos/
    tbx dedupe --json -r photos/

`--min-size` accepte les tailles humaines (`500K`, `1M`, `1G`, `100`).
`--move-to` et `--delete` ne s'exécutent qu'avec `--apply` ; `--delete`
exige en plus `--yes`. `--json` émet un groupe par ligne (JSONL).

### `img resize` — redimensionnement d'images en lot

    tbx img resize --width 1200 -o ./out photos/
    tbx img resize --width 1200 -o ./out --apply photos/
    tbx img resize --width 1200 --height 1200 --fit cover --apply -r photos/
    tbx img resize --width 800 --height 600 --fit fill --apply photo.jpg
    tbx img resize --width 800 --apply photo.jpg
    tbx img resize --width 800 --json photo.jpg

Sans `--output`, `--apply` réécrit les images sur place. Avec `--output DIR`,
les sources ne sont jamais modifiées et les collisions de noms reçoivent un
suffixe `-1`, `-2`, … Formats : BMP, GIF statique, ICO, JPEG, PNG, TIFF, WebP
statique. `--fit` vaut `contain` par défaut ; `cover` remplit et recadre,
`fill` étire. L'orientation EXIF est appliquée et les GIF/WebP animés sont
refusés. Le JPEG est réencodé en qualité 90 ; `--json` émet une ligne par
image.

### `convert` — conversion de données JSON / YAML / CSV / TOML

    tbx convert data.json --to yaml
    tbx convert data.json -o data.toml --apply
    tbx convert data.yaml --to json
    cat data.json | tbx convert --from json --to yaml
    tbx convert data.json -o data.toml

Le format d'entrée est déduit de l'extension du fichier (ou via `--from`),
et le format de sortie de `--to` ou de l'extension de `--output` (`-t` est
un alias de `--to`). Sans `--output`, le document converti est écrit sur
stdout ; avec `--output`, seul un aperçu est affiché tant que `--apply`
n'est pas passé. `--root` (défaut `items`) choisit la clé qui enveloppe un
tableau JSON/YAML de premier niveau pour une sortie TOML.

Le flag global `--json` produit un rapport JSONL (`input`, `output`, `from`,
`to`, `status`, `bytes`) et non le document converti : utilisez
`--to json` sans `--json` pour obtenir des données JSON.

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
