# Images

## 1. Préparer une galerie web

Objectif : générer des copies optimisées dans `./web`, sans toucher aux
originaux.

```bash
# Aperçu
tbx img optimize -o ./web --max-width 1600 --quality 82 -r photos/

# Écriture
tbx img optimize -o ./web --max-width 1600 --quality 82 --apply -r photos/

# Vérifier ce qui a été produit
find web -type f -name '*.webp' | head
tbx --json img optimize -o ./web --max-width 1600 -r photos/ | jq '.data'
```

Pour du JPEG ou du WebP sans perte :

```bash
tbx img optimize -o ./web --format jpeg --quality 85 --apply -r photos/
tbx img optimize -o ./web --lossless --apply -r photos/
```

Pour un lot de miniature uniforme :

```bash
tbx img resize --width 800 --height 600 --fit cover -o ./thumbs -r photos/
tbx img resize --width 800 --height 600 --fit cover -o ./thumbs --apply -r photos/
```

> `img optimize` garde les originaux si `-o` pointe vers un autre dossier.
> Vérifiez la sortie avant de publier.

## 2. Renommer des images par leur contenu et générer les alt text

```bash
# Ollama + modèle vision
ollama serve
ollama pull llava
tbx ai check --image

# Aperçu des noms proposés
tbx img rename-ai --model llava -r photos/

# Renommage réel
tbx img rename-ai --model llava --apply -r photos/

# Alt text + légendes en JSONL
tbx --json img alt-text --model llava -r photos/ > alt-text.jsonl
```

Options utiles :

- `--max-words 4 --max-length 60` pour des noms courts.
- `--provider openai --base-url http://localhost:8000/v1` pour un endpoint
  compatible OpenAI (local ou distant).
- `--local-only` pour interdire tout endpoint non local.

Le renommage IA conserve l'extension et évite les collisions.

## 3. Trouver des doublons visuels

```bash
# Aperçu des groupes proches (hachage perceptuel)
tbx img similar --algo phash -r photos/

# Seuil plus strict
tbx img similar -r --threshold 8 photos/

# Version JSONL pour revue
tbx --json img similar --algo phash -r photos/ | jq '.data'

# Mettre les copies de côté
tbx img similar --move-to ./dupes -r photos/
tbx img similar --move-to ./dupes --apply -r photos/
```

`img similar` compare la perception (aHash, dHash, pHash), pas le contenu
exact : relisez les groupes avant de déplacer.

## 4. OCR d'images scannées et indexation

```bash
# Extraire le texte visible (lecture seule)
tbx ocr --model llava -r scans/

# Sortie JSONL
tbx --json ocr --model llava -r scans/ > scans-ocr.jsonl

# OCR d'un PDF scanné vers un PDF avec couche de texte
tbx pdf ocr -o scan-ocr.pdf --apply scans/document.pdf

# Puis convertir en Markdown indexable
tbx doc to-md scan-ocr.pdf -o notes/ --apply
tbx search index -r notes/
```

Pour un OCR sans IA, utilisez directement `tesseract` ; `tbx` s'appuie sur les
binaires présents pour les PDF (`ocrmypdf`/`tesseract`).

## 5. Nettoyer des images en lot avec un journal

```bash
# Aperçu JSONL, puis inspection des échecs
tbx --json img resize --width 1600 -o ./web -r photos/ \
  > resize-preview.jsonl
jq -c 'select(.ok == false)' resize-preview.jsonl

# Exécution réelle
tbx --json img resize --width 1600 -o ./web --apply -r photos/ \
  > resize-result.jsonl
jq -c 'select(.ok == false)' resize-result.jsonl
```

Ajoutez `--continue-on-error` si vous préférez traiter le reste du lot malgré
un fichier corrompu.

## 6. Vérifier avant publication

```bash
tbx img similar --algo phash -r web/
tbx --json img optimize -o ./web-check --max-width 1600 -r web/ | jq '.data'
```

Contrôlez la taille totale du dossier généré, les dimensions minimales et les
formats pris en charge par votre site. Pour un audit de liens cassés sur la
page finale, voir [Automatisation](automation.md).
