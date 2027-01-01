# Prise en main

## Premier lancement

```bash
tbx hello
tbx hash ./Cargo.toml
tbx doctor
```

## Le réflexe : aperçu, puis `--apply`

Tout outil qui écrit ou déplace des fichiers affiche d'abord un **aperçu**.
Seul `--apply` exécute l'action. `--dry-run` (flag global) gagne toujours et
empêche toute écriture.

```bash
# Aperçu : aucun fichier n'est modifié
tbx rename --replace 'photo-$0' *.jpg

# Exécution réelle
tbx rename --replace 'photo-$0' --apply *.jpg
```

```bash
# Aperçu, puis écriture dans ./web sans toucher aux sources
tbx img optimize -o ./web photos/
tbx img optimize -o ./web --apply photos/
```

## Sortie lisible ou JSONL

```bash
tbx --json hash ./Cargo.toml
```

Chaque événement JSON est enveloppé de façon uniforme :

```json
{"ok":true,"data":{"path":"Cargo.toml","hash":"…","algo":"blake3"},"warnings":[],"errors":[]}
```

Cela rend les commandes composables avec `jq`, un script ou un agent :

```bash
tbx --json rename --replace 'photo-$0' *.jpg | jq -c '.data'
```

## Composer les outils

Les outils lisent stdin et écrivent stdout quand c'est pertinent :

```bash
tbx doc to-md report.pdf | tbx search index --stdin -
```

> `search index` accepte les fichiers et dossiers ; pour un flux ponctuel,
> écrivez d'abord le Markdown dans un fichier puis indexez-le.

Exemple plus courant :

```bash
tbx doc to-md -o notes/ --apply -r documents/
tbx search index -r notes/
tbx search query "conditions de résiliation"
```

## IA locale en trois minutes

```bash
# 1. Démarrer Ollama et récupérer un modèle (hors tbx)
ollama serve &
ollama pull llama3.2

# 2. Vérifier que tbx voit le provider
tbx ai check

# 3. Utiliser l'IA
tbx ai prompt 'Résume ce texte en trois points' -f notes.md
```

Avec `--local-only`, aucune URL non locale n'est contactée. Sans flag, aucune
requête n'est envoyée en dehors du provider configuré.

## Découvrir les commandes

```bash
tbx --help
tbx <commande> --help
tbx <commande> <sous-commande> --help
tbx schema
```

`tbx schema` produit un manifeste JSON des commandes, arguments et garanties de
sûreté — utile aux scripts et aux agents (voir [Découverte machine](reference/machine.md)).
