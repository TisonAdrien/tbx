# Images et OCR

Les commandes `img` sont natives (traitement Rust). `img optimize` utilise
`cwebp` s'il est disponible et retombe sur WebP sans perte sinon. Les
commandes `rename-ai`, `alt-text` et `ocr` appellent un provider IA (Ollama par
défaut).

## `img resize` — redimensionnement

```bash
tbx img resize --width 1200 -o ./out photos/            # aperçu
tbx img resize --width 1200 -o ./out --apply photos/    # écrit dans ./out
tbx img resize --width 1200 --height 1200 --fit cover --apply -r photos/
tbx img resize --width 800 --height 600 --fit fill --apply photo.jpg
tbx img resize --width 800 --apply photo.jpg            # remplace sur place
tbx img resize --width 800 --json photo.jpg
```

- Sans `-o`, le fichier est remplacé sur place (avec `--apply`) — attention.
- `--fit` contrôle le mode : `contain`, `cover`, `fill`, etc.
- `-r` descend dans les sous-dossiers ; `--json` émet un événement par image.

## `img optimize` — optimisation web

```bash
tbx img optimize -o ./web photos/
tbx img optimize -o ./web --apply photos/
tbx img optimize -o ./web --format jpeg --quality 85 --apply -r photos/
tbx img optimize -o ./web --max-width 1600 --max-height 1600 --apply photo.png
tbx img optimize -o ./web --lossless --apply photo.png
tbx img optimize -o ./web --json --apply photo.png
```

- Formats de sortie : WebP (défaut), JPEG, PNG, selon `--format`.
- `--quality`, `--max-width`, `--max-height`, `--lossless`.
- L'original n'est jamais écrasé sans `-o` pointant vers le même chemin et
  `--overwrite` ; avec `-o`, les copies sont écrites dans le dossier cible.
- Le binaire `cwebp` peut être surchargé avec `TBX_CWEBP`.

## `img rename-ai` — renommage par description

```bash
tbx img rename-ai --model llava photos/              # aperçu
tbx img rename-ai --model llava --apply photos/
tbx img rename-ai --base-url http://localhost:11434 --apply photo.jpg
tbx img rename-ai --max-words 4 --max-length 60 --apply -r photos/
```

Le modèle décrit l'image, `tbx` génère un slug SEO, puis renomme. Sans
`--apply`, les noms proposés sont affichés. Le renommage conserve l'extension
et évite les collisions.

## `img alt-text` — texte alternatif

```bash
tbx img alt-text photos/
tbx img alt-text --model llava -r photos/
tbx img alt-text --json photo.png
tbx img alt-text --provider openai --base-url http://localhost:8000/v1 photo.png
```

Produit un texte alternatif et une légende. Lecture seule : aucun fichier n'est
modifié. En `--json`, chaque objet est associé à sa source.

## `img similar` — images perceptuellement proches

```bash
tbx img similar photos/
tbx img similar --recursive --threshold 8 photos/
tbx img similar --algo phash --json photos/
tbx img similar --move-to duplicates/ --apply photos/
```

- Algorithmes disponibles : `ahash`, `dhash`, `phash` (via `--algo`).
- `--threshold` règle la distance maximale.
- Sans `--apply`, les groupes sont seulement affichés ; `--move-to` déplace les
  copies redondantes.

## `ocr` — texte visible dans une image

```bash
tbx ocr scan.png
tbx ocr --model llava -r scans/
tbx ocr --json scan.png
tbx ocr --provider openai --base-url http://localhost:8000/v1 scan.png
```

`ocr` est en lecture seule et renvoie le texte extrait par un modèle de vision.
En `--json`, chaque image produit `{"source","text","status"}` ou un événement
d'erreur. Pour un PDF scanné, préférez `tbx pdf ocr` ; pour une extraction de
texte d'image sans IA, utilisez plutôt `tesseract` directement.

## IA locale pour les images

Ollama doit être lancé et un modèle de vision installé (par exemple `llava`) :

```bash
ollama serve
ollama pull llava
tbx ai check --image
```

Les commandes acceptent `--provider`, `--model`, `--base-url`, `--timeout`,
`--temperature`, `--max-tokens` et `--local-only`. `--local-only` refuse toute
URL de provider non locale (`localhost`, `127.0.0.1`, `::1`).
