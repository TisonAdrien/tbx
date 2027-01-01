# Fichiers et données

## `hello` — démo

```bash
tbx hello
tbx hello Ada
```

Sert de vérification minimale de l'installation.

## `hash` — empreintes de fichiers

Calcule les hashes (BLAKE3 par défaut) de fichiers ou de dossiers.

```bash
tbx hash ./Cargo.toml
tbx hash --json ./Cargo.toml
tbx hash --no-path ./Cargo.toml
```

Utile pour comparer deux copies ou alimenter un manifeste.

## `rename` — renommage en masse

Renomme par regex, modèle, préfixe/suffixe et numérotation automatique. Sans
`--apply`, seul l'aperçu est affiché.

```bash
tbx rename --replace 'photo-$0' *.jpg
tbx rename --regex 'IMG_(\d+)' --replace 'photo-$1' *.jpg
tbx rename --replace 'photo-{num}' --number *.jpg
tbx rename --replace 'x-$0' --apply *.jpg
```

| Option | Effet |
|---|---|
| `--regex` | Motif appliqué au nom sans extension (par défaut le nom entier) |
| `--replace` | Modèle avec `$0`, `$1`, `$name` et `{num}` |
| `--number`, `--number-start`, `--number-step`, `--number-width` | Numérotation et zéro-remplissage |
| `--full` | Applique le motif au nom complet, extension comprise |
| `--ext` | Filtre d'extensions (liste séparée par des virgules) |
| `-r` | Récursion |
| `--overwrite` | Autorise l'écrasement d'une cible existante (refusé par défaut) |

Les préfixes/suffixes peuvent être ajoutés sans regex (`--replace 'photo-$0'`
en est un exemple). Les collisions sont signalées et jamais écrasées sans
`--overwrite`.

## `dedupe` — doublons par contenu

Trouve les fichiers identiques par hash BLAKE3. Le premier fichier de chaque
groupe est conservé.

```bash
tbx dedupe downloads/
tbx dedupe -r --min-size 1M photos/
tbx dedupe --ext jpg,png -r photos/
tbx dedupe --move-to ./dupes --apply -r photos/
tbx dedupe --delete --yes --apply -r photos/
tbx dedupe --json -r photos/
```

```bash
# Aperçu du déplacement, puis exécution
tbx dedupe --move-to ./dupes -r photos/
tbx dedupe --move-to ./dupes --apply -r photos/
```

La suppression exige à la fois `--apply` et `--yes`. En `--json`, un objet par
groupe contient `{"hash","size","files"}`.

## `convert` — JSON, YAML, CSV, TOML

Convertit dans les deux sens, depuis un fichier ou stdin. Le format est déduit
de l'extension ; `--to json` sans global `--json` imprime le document JSON.

```bash
tbx convert data.json --to yaml
tbx convert data.json -o data.toml --apply
tbx convert data.yaml --to json
cat data.json | tbx convert --from json --to yaml
tbx convert data.json -o data.toml
```

Avec `--output`, l'écriture n'a lieu qu'avec `--apply`. Pour un tableau JSON
converti en TOML, `--root` choisit la clé d'enveloppe (par défaut `items`).

## `checksum` — manifestes d'intégrité

Sous-commandes : `create`, `verify`, `audit`.

```bash
tbx checksum create -r docs/ -o CHECKSUMS --apply
tbx checksum verify CHECKSUMS
tbx checksum audit docs/ --manifest CHECKSUMS
```

- `create` écrit un manifeste GNU `sha256sum` ou JSON BLAKE3
  (`--algo blake3|sha256`) ; sans `--apply`, il affiche seulement l'aperçu.
- `verify` détecte l'algorithme ; `--root` résout les chemins sous un autre
  dossier.
- `audit` signale fichiers manquants, modifiés ou non listés.

## `archive` — archives sûres

Sous-commandes : `extract`, `create`, `list`, `verify`. Les archives ZIP et TAR
(dont `.tar.zst`, `.tar.gz`, `.age`) sont prises en charge.

```bash
tbx archive create docs/ -o backup.zip --apply
tbx archive extract backup.zip -o restore/ --apply
tbx archive extract backup.zip -o restore/            # aperçu
tbx archive verify backup.zip
tbx archive list backup.tar.zst
```

L'extraction refuse les chemins absolus, les traversées `..`, les liens et les
archives piégées. Chiffrement avec `age` (`--identity`, `--encrypt-recipient`)
et décompression Zstandard via les binaires externes.

## `data` — SQL, diff et validation

Sous-commandes : `query`, `diff`, `validate`. Entrées CSV, TSV, JSON, JSONL.

```bash
tbx data query data.json 'select name, qty from data order by name'
tbx data query notes.csv --format csv 'select * from data limit 10'
tbx data diff old.json new.json --key id
tbx data validate data.json --schema schema.json
```

- `query` exécute une requête **read-only** SQLite en mémoire, sur la table
  `data` (et le nom du fichier). Limites : `--max-rows`, `--timeout-ms`.
- `diff` compare par clé (`--key` simple ou composite) ou par position ; le
  format `json` contient le détail des lignes ajoutées/supprimées/modifiées.
- `validate` applique un sous-ensemble déterministe de JSON Schema, avec
  `$ref` locaux seulement.

## Bonnes pratiques

- Prévisualisez toujours avant `--apply` ; le mode `--json` aide à filtrer
  l'aperçu avec `jq`.
- Pour les opérations lourdes, utilisez `tbx batch` (voir
  [Automatisation](automation.md)) afin de reprendre après interruption.
- Les écritures sont atomiques quand l'outil le permet ; une cible existante
  n'est remplacée qu'avec `--overwrite`.
