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

## Documentation

Le guide complet — outils, référence, cookbook, contribution et communauté —
vit dans [`docs/`](docs/src/SUMMARY.md). Il est construit avec mdBook par le
workflow [`Docs`](.github/workflows/docs.yml) et publié sur GitHub Pages :

<https://tisonadrien.github.io/tbx/>

Pour le lire ou le modifier localement :

    cargo install mdbook --locked
    mdbook serve docs --open

Les sources des pages sont dans `docs/src/`. Les pages de communauté incluent
directement `CONTRIBUTORS.md` et `BOUNTIES.md`.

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

### `pdf` — fusion, découpe, compression et extraction

    tbx pdf merge -o combined.pdf --apply a.pdf b.pdf
    tbx pdf split -o pages/ book.pdf --apply
    tbx pdf compress -o small.pdf --apply book.pdf
    tbx pdf extract book.pdf
    tbx pdf extract -o out/ --apply book.pdf
    tbx pdf to-img -o pages/ --apply --pages 1-5 book.pdf
    tbx pdf img-to-pdf -o book.pdf --apply cover.png pages/*.png
    tbx pdf ocr -o scan-ocr.pdf --apply scan.pdf
    tbx pdf sanitize -o clean.pdf --apply doc.pdf

`merge` fusionne les PDF dans l'ordre donné, `split` produit un fichier par
page (`<stem>-1.pdf`, `<stem>-2.pdf`, …) et `compress` recompresse les flux
du PDF (sans redimensionner les images ni convertir les polices).
`extract` sort le texte (ou les métadonnées, images et tables demandées) ;
avec `-o` et `--apply`, il écrit `<stem>.txt` et `<stem>.json`.
`to-img` rasterise les pages avec `pdftoppm` ou `mutool`, `img-to-pdf`
assemble des images (une par page, page `auto`, `a4` ou `letter`), `ocr`
ajoute une couche texte avec `ocrmypdf` ou `tesseract` + `pdftoppm`, et
`sanitize` retire métadonnées, JavaScript et pièces jointes (tout par
défaut, ou via `--remove-metadata`, `--remove-js`, `--remove-attachments`).
Toutes les commandes fonctionnent en aperçu sans `--apply` ;
`--overwrite` autorise l'écrasement d'une sortie existante. `--dry-run`
global a toujours priorité. `--tables` sur `extract` renvoie un
avertissement et une liste vide : aucun moteur de tables n'est embarqué.
`tbx img-to-pdf` est un alias de premier niveau de `pdf img-to-pdf`.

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

### `search` — recherche locale hybride BM25 / embeddings

    tbx search index -r notes/
    tbx search index --ext md,txt --db notes.db notes/
    tbx search index --no-embeddings -r notes/
    tbx search query "comment fonctionne l'authentification"
    tbx search query --mode keyword --db notes.db "database config"
    tbx search query --type pdf --path 'docs/*' --top-k 10 --json "API"
    tbx search query --answer "où est configurée la clé API ?"

`search index` découpe les fichiers en chunks (1000 caractères avec 200 de
chevauchement par défaut) et les indexe dans SQLite (`--db`,
`.tbx-search.db` par défaut). En plus du texte et du code, il traverse les
PDF, DOCX/XLSX/PPTX, HTML, EPUB, e-mails et notebooks via le moteur de
`extract`, les archives ZIP/TAR/TAR.GZ (TAR.ZST si `zstd` est installé),
les fichiers suivis d'un dépôt Git et les tables SQLite. Les fichiers
inchangés sont ignorés grâce à un hash BLAKE3. Le modèle d'embedding et les
paramètres de découpage sont enregistrés dans la base et doivent
correspondre aux requêtes suivantes.

`search query` utilise par défaut le mode `hybrid`, qui fusionne le score
BM25 de FTS5 et la similarité cosinus des embeddings par reciprocal-rank
fusion (k=60). `--mode keyword` fonctionne sans provider IA, `--mode
semantic` exige des embeddings et échoue proprement si le provider est
indisponible. Des filtres `--type`, `--ext`, `--path`, `--since`,
`--git-revision` et `--commit` ciblent les résultats ; `--answer` demande une
réponse au modèle de chat avec citations. `--dry-run` affiche l'aperçu sans
écrire la base. `--json` émet une ligne par fichier ou par résultat (ou une
enveloppe globale selon la commande).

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

### `doc to-md` — documents vers Markdown

    tbx doc to-md report.pdf
    tbx doc to-md -o out/ --apply notes/ -r
    tbx doc to-md --pages 1-3 --json report.pdf
    tbx doc to-md --engine native report.docx

Convertit PDF, Office (DOCX/XLSX/PPTX), HTML, EPUB, e-mails, notebooks et
texte en Markdown. Sans `-o`, le Markdown est écrit sur stdout ; avec `-o`,
`--apply` écrit `<stem>.md` et `<stem>.json` (métadonnées/segments). Les
options `--recursive`, `--ext`, `--pages`, `--assets`, `--ocr`, `--engine`
(`auto`, `native`, `pandoc`, `markitdown`, `docling`) et `--overwrite`
contrôlent l'extraction. Le moteur natif ne nécessite aucun binaire
externe.

### `checksum` — manifestes et audit d'intégrité

    tbx checksum create -r docs/ -o CHECKSUMS --apply
    tbx checksum verify CHECKSUMS
    tbx checksum audit docs/ --manifest CHECKSUMS

`create` produit un manifeste BLAKE3 par défaut (ou `--algo sha256`),
`verify` accepte aussi le format GNU sha256sum, et `audit` compare un
arbre à un manifeste en signalant fichiers modifiés, manquants ou nouveaux.
`--root` déplace la résolution des chemins lors de la vérification ;
`--dry-run`, `--overwrite` et `--json` s'appliquent comme ailleurs.

### `archive` — archives sûres et vérifiées

    tbx archive create docs/ -o backup.zip --apply
    tbx archive extract backup.zip -o restore/ --apply
    tbx archive verify backup.zip

`create` fabrique ZIP, TAR, TAR.GZ ou TAR.ZST (et TAR chiffré avec age via
`--encrypt-recipient`), avec `--exclude` et `--overwrite`. `extract` est un
aperçu tant que `--apply` n'est pas passé et refuse les chemins absolus,
`..`, les liens symboliques/matériels et fichiers spéciaux, les entrées
chiffrées ou en collision, et les destinations existantes sans
`--overwrite`. Des limites protègent contre les bombes de décompression ;
les archives `.age` se lisent avec `--identity`. `verify` contrôle
l'intégrité et les manifestes de checksums.

### `img similar` — quasi-doublons perceptuels

    tbx img similar photos/
    tbx img similar --recursive --threshold 8 photos/
    tbx img similar --algo phash --json photos/
    tbx img similar --move-to duplicates/ --apply photos/

Groupe les images visuellement proches grâce à dHash ou pHash et une
distance de Hamming (`--threshold`, défaut 8). Le premier fichier de chaque
groupe est conservé ; `--move-to DIR --apply` déplace les autres, sans
jamais supprimer. `--apply` seul reste un rapport. Les fichiers illisibles
sont ignorés avec un avertissement.

### `data` — requêtes, diff et validation

    tbx data query data.json 'select name, qty from data order by name'
    tbx data query notes.csv --format csv 'select * from data limit 10'
    tbx data diff old.json new.json --key id
    tbx data validate data.json --schema schema.json

`query` exécute un SELECT/WITH en lecture seule sur un fichier CSV, TSV,
JSON ou JSONL chargé dans une table `data` (SQLite en mémoire) ; le format
de sortie est `json`, `jsonl`, `csv` ou `table`. `diff` compare deux jeux
par clé (simple ou composite, `--key region,id`) ou par position. `validate`
applique un sous-ensemble déterministe de JSON Schema (schémas et `$ref`
locaux).

### `einvoice` — factures électroniques

    tbx einvoice validate invoice.xml
    tbx ai extract --preset invoice -o invoice.json --apply invoice.pdf
    tbx einvoice export invoice.json --format xrechnung-ubl -o invoice.xml --apply

`validate` vérifie un XML UBL/CII (structure et règles métier de base) et
`export` génère un XML depuis un résultat d'`ai extract` ou des champs bruts
pour `xrechnung-ubl`, `peppol-bis`, `ubl`, `cii` ou `factur-x`. L'export
Factur-X produit le XML CII, pas un PDF/A-3 packagé ; les résultats marqués
`needs_review` doivent être relus avant export.

### `meeting` — transcription et compte rendu

    tbx meeting --srt meeting.srt --summary --chapters --actions \
      -o out/ --apply meeting.mp3

Transcrit via Whisper (`--model`, `--language`, `--whisper-bin`) puis
produit, avec `--apply`, `notes.md`, `notes.json` et `transcript.srt` :
résumé, chapitres horodatés et actions (fournis par le provider IA), ou
traduction avec `--translate`. `--checkpoint` et `--resume` reprennent une
transcription ou des résultats IA en cache. Sans `--apply`, la commande
montre le plan sans lancer Whisper ni l'IA.

### `media` et `web` — médias, captures et liens

    tbx media fetch "https://exemple.fr/video" -o downloads/ --subtitles --apply
    tbx web screenshot https://example.com -o page.png --apply
    tbx web screenshot https://example.com -o full.png --full-page --apply
    tbx web linkcheck https://example.com --json

`media fetch` encapsule `yt-dlp` (audio seul, format, sous-titres avec
`--subtitles` / `--sub-langs`) et affiche l'aperçu sans `--apply`.
`web screenshot` utilise un navigateur Chromium headless ; `--full-page` et
`--selector` passent par Playwright. `web linkcheck` vérifie les statuts
HTTP et, avec `--anchors`, les ancres, puis sort en erreur si un lien est
cassé.

### `ai prompt`, `ai chat`, `ai check` et `ai extract`

    tbx ai prompt --no-cache --print-request 'Résume ce texte'
    tbx ai prompt -f notes.md --schema schema.json --cache 'Extraire les champs'
    tbx ai chat --session revue
    tbx ai check --provider ollama
    tbx ai extract --preset invoice -o invoice.json --apply invoice.pdf

`ai prompt` est le socle générique : stdin ou `--file`, modèles de prompt,
schéma JSON, cache SQLite et `--print-request` pour inspecter la requête
sans l'envoyer. `ai chat` conserve des sessions multi-tours dans un fichier
local ; `ai check` teste le provider, les modèles et les capacités
chat/image/embeddings/tools. `ai extract` applique un schéma (ou un preset
`invoice`, `receipt`, `contract`), conserve les preuves par champ, effectue
des contrôles déterministes et signale les champs à revoir (`needs_review`).
Le mode local est le défaut ; `--local-only` refuse toute URL de provider
non locale.

### `doctor` — diagnostic

    tbx doctor
    tbx doctor --offline
    tbx --json doctor

Détecte les binaires externes (Whisper, Tesseract, poppler, yt-dlp,
navigateurs, age, zstd, git, pandoc…), l'espace disque, les variables
d'environnement et les index locaux. Le provider IA par défaut est Ollama ;
`--offline` évite tout appel réseau et `--json` fournit un rapport complet.

### `schema` et `mcp` — découverte machine et agents

    tbx schema
    tbx mcp serve
    tbx mcp serve --allow search,doc --readonly

`schema` expose le manifeste machine-readable des commandes, sous-commandes
et options. `mcp serve` implémente MCP sur stdio (`initialize`,
`tools/list`, `tools/call`) et expose par défaut `search,doc,doctor,schema,
checksum,data,web` ; `--allow` restreint cette liste, `--readonly` refuse
les flags de sortie/mutation et les sous-commandes destructrices, et
`--timeout` borne chaque appel. Les paramètres sont passés comme argv, sans
shell.

### `batch` — file de travaux avec checkpoint

    tbx batch run jobs.jsonl
    tbx batch run jobs.jsonl --jobs 4 --apply
    tbx batch run jobs.jsonl --resume --apply
    tbx batch status .tbx/batch.state

`batch run` lit un manifeste JSONL (formes `args`, `command` ou
`tool`/`file`/`options`), affiche le plan sans `--apply`, exécute les jobs
avec parallélisme (`--jobs`), retries et timeout, puis écrit un checkpoint
atomique. `--resume` ignore les jobs déjà réussis et retente les échecs ;
`batch status` résume l'état. Les commandes ne passent jamais par un shell.
Le code de sortie est non nul si un job échoue ou si le checkpoint ne peut
pas être enregistré.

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

Le scaffold automatique crée le module, l'enregistre dans la CLI et ajoute sa
page de documentation :

    scripts/tbx-new-tool word-count --description "Compte les mots dans des fichiers"

Puis remplacez le `TODO` par le comportement réel et complétez la page générée.
Les options `--root`, `--no-docs` et `--description` sont détaillées dans
[le guide d'ajout d'un outil](docs/src/contributing/new-tool.md). Le contrat
commun (aperçu sans `--apply`, `--dry-run`, JSONL, sécurité) est dans
[CONTRIBUTING.md](CONTRIBUTING.md).

## Recherche de commandes

Le backlog des prochaines commandes (priorisation, cas rares, rôle de l'IA,
patterns transverses et anti-objectifs) est décrit dans
[la recherche de commandes](docs/src/reference/command-research.md).

## Contribution et communauté

- [CONTRIBUTING.md](CONTRIBUTING.md) — environnement, contrat commun, tests et
  pull requests.
- [Ajouter un outil](docs/src/contributing/new-tool.md) et
  [Documentation, labels et CI](docs/src/contributing/docs-labels.md).
- [BOUNTIES.md](BOUNTIES.md) — programme de bounties, périmètre et récompenses.
- [CONTRIBUTORS.md](CONTRIBUTORS.md) — contributeurs, généré depuis l'historique
  Git.
- Labels : `good first issue`, `new tool`, `ai`, `safety` et `bounty` — voir
  [la documentation des labels](docs/src/contributing/docs-labels.md).
- Issues et PR : formulaires dans `.github/ISSUE_TEMPLATE/` et template
  `.github/pull_request_template.md`. Chaque PR fusionnée reçoit un
  remerciement automatique.

## Licence

MIT
