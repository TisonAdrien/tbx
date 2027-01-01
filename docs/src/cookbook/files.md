# Fichiers

## 1. Nettoyer des noms de photos

Objectif : préfixer tous les JPEG d'un dossier, sans toucher aux originaux
avant validation.

```bash
cd ~/Photos/voyage

# Aperçu
tbx rename --regex '(.+)\.(jpg|jpeg)$' --full --replace 'vacances-$1.$2' *.JPG

# Si le résultat convient
tbx rename --regex '(.+)\.(jpg|jpeg)$' --full --replace 'vacances-$1.$2' --apply *.JPG
```

Alternative plus simple pour ajouter un préfixe :

```bash
tbx rename --replace 'vacances-$0' *.jpg
tbx rename --replace 'vacances-$0' --apply *.jpg
```

- Les collisions sont signalées ; ajoutez `--number` pour un suffixe
  numérique :
  `tbx rename --replace 'vacances-{num}' --number --apply *.jpg`.
- Vérifiez les accents et les espaces : `--json` affiche les noms exacts.

## 2. Dédoublonner un dossier de téléchargements

```bash
# Voir les groupes de doublons (conserve le premier de chaque groupe)
tbx dedupe --recursive --min-size 100K ~/Downloads

# Les mettre de côté plutôt que les supprimer
tbx dedupe -r --min-size 100K --move-to ~/Downloads/_dupes ~/Downloads
tbx dedupe -r --min-size 100K --move-to ~/Downloads/_dupes --apply ~/Downloads

# Suppression définitive : aperçu puis --apply --yes
tbx dedupe -r --delete --yes --apply ~/Downloads
```

Bonnes pratiques :

- Filtrez par type (`--ext jpg,png`) pour un premier passage.
- Après le déplacement, inspectez `_dupes` avant de supprimer.
- `--json` émet un objet par groupe (`hash`, `size`, `files`).

## 3. Convertir des fichiers de configuration

```bash
tbx convert settings.json --to yaml
tbx convert settings.yaml --to json
tbx convert settings.toml --to json -o settings.json --apply
tbx convert data.csv --to json -o data.json --apply
```

Pour un tableau JSON destiné à TOML, choisissez la clé d'enveloppe :

```bash
tbx convert items.json --to toml --root items -o items.toml --apply
```

Sans `-o`, la sortie va sur stdout : utile pour un pipe.

## 4. Interroger un CSV sans base de données

```bash
tbx data query ventes.csv \
  'select region, sum(montant) as total from data group by region order by total desc'
```

```bash
tbx data query --format csv notes.csv 'select * from data limit 10'
tbx data query --max-rows 0 --json notes.csv 'select count(*) as n from data'
```

- Lecture uniquement, SQLite en mémoire, limite de temps et de lignes.
- La table s'appelle `data` (ou le nom du fichier).

## 5. Comparer deux exports

```bash
tbx data diff old.json new.json --key id
tbx data diff --format table old.csv new.csv --key id
tbx --json data diff old.json new.json --key region,id | jq '.data.summary'
```

`--key` accepte une clé composite ; sans `--key`, la comparaison se fait par
position.

## 6. Valider des données contre un schéma

```bash
tbx data validate data.json --schema schema.json
tbx --json data validate data.csv --schema schema.json | jq '.data.errors'
```

Le validateur supporte un sous-ensemble déterministe de JSON Schema (types,
requis, propriétés, items, `$ref` locaux).

## 7. Sauvegarde vérifiable

```bash
# 1. Archive
tbx archive create docs/ -o backups/docs-$(date +%F).tar.gz

# 2. Vérifier l'archive
tbx archive verify backups/docs-$(date +%F).tar.gz

# 3. Au moment de l'écriture
tbx archive create docs/ -o backups/docs-$(date +%F).tar.gz --apply

# 4. Manifeste d'intégrité pour un contrôle ultérieur
tbx checksum create -r docs/ -o checksums/docs.sha256 --apply
```

Vérifier plus tard :

```bash
tbx checksum verify checksums/docs.sha256
tbx checksum audit docs/ --manifest checksums/docs.sha256
tbx archive list backups/docs-2027-01-01.tar.gz
```

Chiffrement avec `age` :

```bash
tbx archive create secrets/ -o secrets.tar.gz.age \
  --encrypt-recipient age1… --apply

tbx archive extract secrets.tar.gz.age -o restore/ \
  --identity ~/.age/key.txt --apply
```

## 8. Extraire une archive sans se faire piéger

```bash
# Aperçu d'abord
tbx archive extract telechargement.zip -o incoming/

# Extraction réelle
tbx archive extract telechargement.zip -o incoming/ --apply

# Vérification avant extraction
tbx archive verify telechargement.zip
tbx archive list telechargement.zip
```

Les chemins absolus, traversées `..`, liens et bombes sont refusés.
