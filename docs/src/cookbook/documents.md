# Documents

## 1. PDF vers Markdown et index de recherche

```bash
# Conversion d'un document, Markdown sur stdout
tbx doc to-md report.pdf

# Conversion d'un dossier vers ./notes, avec écriture
tbx doc to-md -r documents/ -o notes/

# Exécution réelle
tbx doc to-md -r documents/ -o notes/ --apply

# Indexation
tbx search index -r notes/
tbx search query "conditions de résiliation"
```

Options utiles :

- `--pages 1-3,5` pour un PDF partiel.
- `--assets` pour extraire les images.
- `--engine native|pandoc|markitdown|docling` si un moteur donne un meilleur
  rendu.
- `--json` pour un événement par document.

## 2. PDF scanné : OCR puis conversion

```bash
# Aperçu
tbx pdf ocr -o scan-ocr.pdf scans/contrat.pdf

# Ajout de la couche de texte
tbx pdf ocr -o scan-ocr.pdf --apply scans/contrat.pdf

# Vérifier le résultat
tbx pdf extract --text scan-ocr.pdf | head

# Convertir en Markdown et indexer
tbx doc to-md scan-ocr.pdf -o notes/ --apply
tbx search index -r notes/
```

Langues : `--lang fra+eng` avec Tesseract. Moteur forcé :
`--engine tesseract`. Sans binaire OCR disponible, la commande échoue avec un
message explicite.

## 3. Fusionner, découper et compresser un PDF

```bash
# Fusion des chapitres
tbx pdf merge -o livre.pdf chapitre-*.pdf
tbx pdf merge -o livre.pdf --apply chapitre-*.pdf

# Une page par fichier
tbx pdf split -o pages/ --apply livre.pdf

# Compression (toujours vérifier avant de remplacer)
tbx pdf compress -o livre-compact.pdf livre.pdf --apply
tbx pdf compress -o livre.pdf --apply --overwrite livre.pdf
```

Travaillez dans un dossier de sortie, comparez visuellement `livre.pdf` et
`livre-compact.pdf`, puis renommez.

## 4. Extraire le texte, les métadonnées et les images

```bash
# Texte brut
tbx pdf extract --text rapport.pdf

# Pages sélectionnées
tbx pdf extract --pages 1-3 --text rapport.pdf

# Métadonnées seules
tbx pdf extract --metadata rapport.pdf

# Texte + JSON de métadonnées dans un dossier
tbx pdf extract -o out/ --apply rapport.pdf

# Images intégrées
tbx pdf extract --images -o assets/ --apply rapport.pdf
```

Les tables sont un cas difficile : `--tables` est limité et avertit quand aucun
moteur n'est disponible. Pour un tableau structuré, convertissez d'abord en
Markdown avec `doc to-md`, puis relisez ou extrayez dans une étape séparée.

## 5. Pages PDF en images (et l'inverse)

```bash
# Aperçu, puis rendu PNG 150 dpi (défaut)
tbx pdf to-img -o pages/ rapport.pdf
tbx pdf to-img -o pages/ --apply rapport.pdf

# Résolution et format
tbx pdf to-img -o pages/ --apply --dpi 300 --format jpeg rapport.pdf

# Page 1 à 5 seulement
tbx pdf to-img -o pages/ --apply --pages 1-5 rapport.pdf

# Construire un PDF depuis des images
tbx pdf img-to-pdf cover.png pages/*.png -o assemble.pdf
tbx pdf img-to-pdf cover.png pages/*.png -o assemble.pdf --apply
```

`to-img` nécessite `pdftoppm` ou `mutool` ; `img-to-pdf` accepte
`--page-size a4`.

## 6. Nettoyer un PDF avant partage

```bash
tbx pdf sanitize -o clean.pdf rapport.pdf
tbx pdf sanitize -o clean.pdf --apply rapport.pdf

# Retirer seulement ce qui vous intéresse
tbx pdf sanitize -o clean.pdf --apply \
  --remove-metadata --remove-js rapport.pdf
```

Par défaut, métadonnées, JavaScript et pièces jointes sont retirés. Vérifiez
ensuite le texte et l'ouverture du PDF dans deux lecteurs.

## 7. Facture PDF vers données et XML

```bash
# 1. Extraire avec preuves et contrôles
tbx ai extract --preset invoice --evidence --review \
  -o invoice.json --apply facture.pdf

# 2. Relire les champs needs_review dans invoice.json
jq '.data | {needs_review, data}' invoice.json

# 3. Exporter en XML une fois le résultat valide
tbx einvoice export invoice.json --format xrechnung-ubl \
  -o facture.xml --apply

# 4. Valider le XML produit
tbx einvoice validate facture.xml
```

Formats d'export : `xrechnung-ubl`, `peppol-bis`, `ubl`, `cii`, `factur-x`.
`--force` contourne le blocage sur `needs_review`, mais corrigez d'abord les
champs litigieux. Le XML est prévisualisé sans `--apply`.

## 8. Traiter un lot de contrats avec reprise

```bash
tbx ai extract --preset contract \
  --checkpoint .tbx/contracts.state \
  -o contrats.jsonl --apply contrats/

# Reprendre après interruption (les échecs sont retentés)
tbx ai extract --preset contract --resume \
  --checkpoint .tbx/contracts.state \
  -o contrats.jsonl --apply contrats/
```

Le checkpoint et la sortie ne sont écrits qu'avec `--apply` ; `--overwrite`
repart comme un nouveau lot.
