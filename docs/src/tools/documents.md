# Documents et PDF

## `doc to-md` — documents vers Markdown

Convertit PDF, Office, HTML, EPUB, e-mails et notebooks en Markdown, avec
métadonnées et assets optionnels.

```bash
tbx doc to-md report.pdf
tbx doc to-md -o out/ --apply notes/ -r
tbx doc to-md --pages 1-3 --json report.pdf
tbx doc to-md --engine native report.docx
```

| Option | Effet |
|---|---|
| `-o DIR` | Dossier de sortie ; sans lui, le Markdown est imprimé |
| `--engine auto\|native\|pandoc\|markitdown\|docling` | Moteur d'extraction |
| `--pages 1-3,5` | Sélection de pages pour les PDFs |
| `--assets` | Extrait les images et pièces jointes |
| `--ocr`, `--ocr-lang fra+eng` | tente l'OCR sur un PDF scanné |
| `-r` | Récursion dans les dossiers |
| `--apply`, `--overwrite` | Écriture et remplacement |

Le moteur `auto` utilise l'extracteur natif Rust et bascule vers un outil
externe s'il est disponible. UTF-8, tableaux et noms de fichiers complexes sont
préservés autant que possible.

## PDF — `merge`, `split`, `compress`

```bash
tbx pdf merge -o combined.pdf a.pdf b.pdf            # aperçu
tbx pdf merge -o combined.pdf --apply a.pdf b.pdf    # écrit
tbx pdf merge -o combined.pdf --apply --overwrite a.pdf b.pdf
tbx pdf split -o pages/ book.pdf
tbx pdf split -o pages/ --apply book.pdf
tbx pdf compress -o small.pdf book.pdf
tbx pdf compress -o small.pdf --apply book.pdf
tbx pdf compress -o book.pdf --apply --overwrite book.pdf
```

- `merge` conserve l'ordre des fichiers.
- `split` écrit une page par fichier dans `-o`.
- `compress` réduit les flux ; vérifiez toujours le résultat avant de remplacer
  l'original (`--overwrite`).

## PDF — `extract`

```bash
tbx pdf extract book.pdf                              # texte sur stdout
tbx pdf extract -o out/ --apply book.pdf              # .txt + .json
tbx pdf extract --pages 1-3 --text book.pdf
tbx pdf extract --metadata book.pdf
tbx pdf extract --images -o assets/ --apply scan.pdf
tbx pdf extract --tables book.pdf
```

- Le texte est envoyé sur stdout par défaut ou écrit avec `-o` et `--apply`.
- `--metadata` isole les métadonnées ; `--text` limite au texte.
- `--pages` accepte `1-3,5`.
- `--images` extrait les images intégrées dans un dossier.
- `--tables` est limité : l'outil émet un avertissement quand aucun moteur de
  tables n'est disponible. Utilisez `doc to-md` ou un outil spécialisé pour un
  vrai tableau structuré.

## PDF — `to-img` et `img-to-pdf`

```bash
tbx pdf to-img -o pages/ book.pdf
tbx pdf to-img -o pages/ --apply book.pdf
tbx pdf to-img -o pages/ --apply --dpi 300 --format jpeg book.pdf
tbx pdf to-img -o pages/ --pages 1-5 --apply book.pdf
tbx pdf img-to-pdf cover.png pages/*.png -o book.pdf
tbx pdf img-to-pdf cover.png pages/*.png -o book.pdf --apply
tbx pdf img-to-pdf -o book.pdf --apply --page-size a4 photo.jpg
```

`to-img` nécessite `pdftoppm` ou `mutool` ; `--format` choisit PNG, JPEG ou
WebP, `--dpi` la résolution, `--pages` la sélection.

## PDF — `ocr` et `sanitize`

```bash
tbx pdf ocr -o scan-ocr.pdf --apply scan.pdf
tbx pdf ocr -o scan-ocr.pdf --apply --lang fra+eng scan.pdf
tbx pdf ocr -o scan-ocr.pdf --apply --engine tesseract scan.pdf
tbx pdf sanitize -o clean.pdf --apply doc.pdf
tbx pdf sanitize -o clean.pdf --apply --remove-js --remove-attachments doc.pdf
tbx pdf sanitize -o clean.pdf --apply --remove-metadata doc.pdf
```

- `ocr` ajoute une couche de texte ; moteurs : `ocrmypdf` ou `tesseract`
  (auto-détectés).
- `sanitize` retire métadonnées, JavaScript et pièces jointes ; par défaut les
  trois, ou sélectivement.

## `einvoice` — factures électroniques

```bash
tbx einvoice validate invoice.xml
tbx einvoice export invoice.json --format xrechnung-ubl -o invoice.xml --apply
```

- `validate` applique des contrôles structurels et métier de base à un XML
  UBL/CII.
- `export` produit UBL ou CII (`xrechnung-ubl`, `peppol-bis`, `ubl`, `cii`,
  `factur-x`). L'entrée est le JSON produit par `tbx ai extract` ou un objet de
  champs brut ; `--force` permet d'exporter un résultat marqué
  `needs_review`, mais mieux vaut corriger les champs d'abord.

## Chaîne typique

```bash
# PDF scanné -> Markdown cherchable
tbx pdf ocr -o scan-ocr.pdf --apply scan.pdf
tbx doc to-md scan-ocr.pdf -o notes/ --apply

# Facture PDF -> données -> XML
tbx ai extract --preset invoice -o invoice.json --apply invoice.pdf
tbx einvoice export invoice.json --format xrechnung-ubl -o invoice.xml --apply
```
