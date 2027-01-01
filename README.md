# tbx

> Boîte à outils open-source en Rust pour les tâches répétitives.

`tbx` regroupe dans **un seul binaire** des outils que tu recodes sans
cesse : renommage en masse, dédoublonnage, images, conversion de données,
PDF, audio, recherche sémantique et mini serveur HTTP — avec une couche IA
optionnelle (locale par défaut).

## Philosophie

- **Composable** — chaque outil lit stdin / écrit stdout, supporte --json
- **Sûr par défaut** — --dry-run sur toute action destructive
- **Local-first pour l'IA** — Ollama par défaut, API cloud en option
- **Un seul binaire** — pattern busybox : tbx NOM-OUTIL [args]

## Installation

    cargo install --git https://github.com/TisonAdrien/tbx

Depuis un checkout local :

    cargo install --path crates/tbx-cli --locked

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

### `ai-core` — fournisseurs IA (Ollama + OpenAI-compatible)

Les outils IA de `tbx` passent par la même couche de providers :

- **Ollama** par défaut (`http://localhost:11434`), pour rester local-first ;
- **OpenAI-compatible** avec `--provider openai` et `--base-url` (ou
  `OPENAI_BASE_URL`), pour un serveur local ou cloud.

Options communes : `--provider`, `--model`, `--base-url`, `--timeout`
(défaut 120 s). Variables : `TBX_AI_PROVIDER`, `TBX_AI_MODEL`,
`TBX_AI_BASE_URL`, `TBX_AI_API_KEY`, `TBX_AI_TIMEOUT`, ainsi que
`OLLAMA_HOST` / `OLLAMA_MODEL` et `OPENAI_BASE_URL` / `OPENAI_API_KEY`.
Les images sont orientées selon l'EXIF, réduites à 1600 px maximum et
envoyées en PNG. Les modèles utilisés doivent donc accepter les images
(par exemple `llava` ou `gpt-4o-mini`).

Pour les embeddings (`search`), les modèles par défaut sont
`nomic-embed-text` (Ollama) et `text-embedding-3-small` (OpenAI-compatible).
Les endpoints sont `/api/embed` (avec repli `/api/embeddings`) et
`/embeddings`.

### `img rename-ai` — renommage SEO par contenu

    tbx img rename-ai --model llava photos/
    tbx img rename-ai --model llava --apply photos/
    tbx img rename-ai --max-words 4 --max-length 60 --apply -r photos/
    tbx img rename-ai --provider openai --base-url http://localhost:8000/v1 --apply photo.jpg

Le modèle propose un slug descriptif, normalisé en ASCII (minuscules,
chiffres et tirets), limité par `--max-words` (défaut 6) et `--max-length`
(défaut 80). Sans `--apply`, seul un aperçu est affiché ; les renommages
utilisent la détection de conflits et le processus en deux phases de
`tbx rename`. Un fichier cible déjà présent est un conflit, sauf avec
`--overwrite`.

### `img alt-text` — alt + légende

    tbx img alt-text photo.png
    tbx img alt-text --model llava -r photos/
    tbx img alt-text --json photo.png

Outil en lecture seule : il n'écrit aucun fichier. Il produit un texte
alternatif et une légende pour l'accessibilité et le SEO. `--json` émet
une ligne par image.

### `ocr` — extraction de texte d'image

    tbx ocr scan.png
    tbx ocr --model llava -r scans/
    tbx ocr --json scan.png

Outil en lecture seule : il affiche le texte visible extrait de l'image,
ou une ligne JSONL par image avec `--json`.

### `img optimize` — images prêtes pour le web

    tbx img optimize -o ./web photos/
    tbx img optimize -o ./web --apply photos/
    tbx img optimize -o ./web --format jpeg --quality 85 --apply -r photos/
    tbx img optimize -o ./web --max-width 1600 --lossless --apply photo.png
    tbx img optimize -o ./web --json --apply photo.png

Sans `--apply`, seul un aperçu est affiché ; `--output` est obligatoire et
les sources ne sont jamais modifiées. Les images sont redimensionnées dans
une boîte (`--max-width` / `--max-height`, 1920 par défaut), orientées selon
l'EXIF, et les autres métadonnées sont retirées. Les collisions de noms
reçoivent un suffixe `-1`, `-2`, … Les formats de sortie sont `webp`
(défaut), `jpeg` et `png`. Le WebP avec perte utilise `cwebp` s'il est
disponible (`TBX_CWEBP` pour le chemin), sinon il retombe en sans perte ;
`--lossless` force le sans perte. `--quality` (défaut 80) s'applique au JPEG
et au WebP avec perte.

### `pdf` — fusion, découpe et compression

    tbx pdf merge -o combined.pdf a.pdf b.pdf
    tbx pdf merge -o combined.pdf --apply a.pdf b.pdf
    tbx pdf split -o pages/ book.pdf --apply
    tbx pdf compress -o small.pdf --apply book.pdf

`merge` fusionne les PDF dans l'ordre donné, `split` produit un fichier par
page (`<stem>-1.pdf`, `<stem>-2.pdf`, …) et `compress` recompresse les flux
du PDF (sans redimensionner les images ni convertir les polices). Les trois
commandes fonctionnent en aperçu sans `--apply` ; `--overwrite` autorise
l'écrasement d'une sortie existante. `--dry-run` global a toujours priorité.

### `download` — téléchargement parallèle avec reprise

    tbx download https://example.com/a.zip -o downloads/
    tbx download -j 8 url1 url2 -o downloads/
    tbx download --json url1
    tbx download --dry-run url1

Les fichiers déjà présents sont repris avec une requête HTTP `Range` ;
`--overwrite` redémarre de zéro. `--dry-run` n'accède pas au réseau et
n'écrit rien. `--json` émet un objet par URL.

### `audio transcribe` — transcription locale avec Whisper

    tbx audio transcribe --model ~/models/ggml-base.bin talk.mp3
    tbx audio transcribe --model base --engine whisper talk.mp3
    tbx audio transcribe --model ~/models/ggml-base.bin -o talk.txt --apply talk.mp3
    tbx audio transcribe --model ~/models/ggml-base.bin --json talk.mp3

Aucun moteur Whisper n'est embarqué : `tbx` appelle un binaire externe
(`whisper-cli` / `whisper-cpp` pour whisper.cpp, ou `whisper` pour
openai-whisper) et ne télécharge aucun modèle. Le moteur est détecté
automatiquement, ou forcé avec `--engine` ; le binaire peut être choisi via
`--whisper-bin` ou `TBX_WHISPER_BIN`. `--model`, `--language` et `--threads`
sont transmis à Whisper. Sans `--output`, le transcript est écrit sur stdout ;
avec `--output FILE`, `--apply` est requis pour écrire. `--dry-run` empêche
l'exécution de Whisper.

### `search` — recherche sémantique locale

    tbx search index -r notes/
    tbx search index --ext md,txt --db notes.db notes/
    tbx search query "comment fonctionne l'authentification"
    tbx search query --top-k 10 --json "database config"
    tbx search query --answer "où est configurée la clé API ?"

`search index` découpe les fichiers texte en chunks (1000 caractères avec
200 de chevauchement par défaut) et les indexe dans SQLite (`--db`,
`.tbx-search.db` par défaut). Les fichiers inchangés sont ignorés. Le modèle
d'embedding et les paramètres de découpage sont enregistrés dans la base et
doivent correspondre lors des requêtes suivantes. `search query` effectue
une recherche par similarité cosinus et `--answer` demande en plus une
réponse au modèle de chat à partir des meilleurs chunks. Les embeddings
passent par le provider IA configuré (`--provider`, `--embed-model`).
`--dry-run` affiche l'aperçu sans écrire la base. `--json` émet une ligne
par fichier ou par résultat.

### `serve` — mini serveur HTTP local

    tbx serve ./site
    tbx serve ./site --port 8080 --spa --cors
    tbx --json serve ./site

Sert un dossier en HTTP local (`--bind` 127.0.0.1, `--port` 8080, `0` pour
un port libre). Gère `GET`, `HEAD`, les requêtes `Range`, le listing des
répertoires, `--index` (défaut `index.html`), `--spa` pour les applications
mono-page et `--cors`. Les chemins sont confinés au dossier servi. Avec
`--json`, le démarrage et chaque requête sont journalisés en JSONL.

### `completions` et `man` — intégration shell et documentation

    tbx completions bash
    tbx completions zsh
    tbx completions fish
    tbx completions powershell
    tbx man
    tbx man img resize

`completions` génère le script pour bash, zsh, fish, powershell ou elvish.
`man` génère la page de manuel de `tbx` ou d'une sous-commande.

## Flags globaux

    tbx --dry-run rename ...
    tbx --json hash ./file.txt
    tbx -q hash ./file.txt

Avec `--json`, chaque commande émet des événements JSONL enveloppés de façon
uniforme :

    {"ok":true,"data":{...},"warnings":[],"errors":[]}

`ok` vaut `false` en cas d'échec, avec le message dans `errors` ; la commande
renvoie alors un code de sortie non nul. `data` contient l'événement métier
(un objet par fichier, groupe, requête ou URL selon l'outil). Les messages
humains restent sur stdout en mode normal et ne polluent jamais le JSONL.
Pour `convert` et `search query`, `--json` produit le rapport ou les
résultats, pas le document converti ni une réponse texte.

## Ajouter un outil

Voir CONTRIBUTING.md. En résumé :

1. Créer un fichier dans crates/tbx-tools/src/
2. Implémenter le trait Tool
3. Enregistrer dans Cmd (crates/tbx-cli/src/main.rs)

## Recherche de commandes

Le backlog des prochaines commandes (priorisation, cas rares, rôle de l'IA,
patterns transverses et anti-objectifs) est décrit dans
[docs/COMMAND_RESEARCH.md](docs/COMMAND_RESEARCH.md).

## Licence

MIT
