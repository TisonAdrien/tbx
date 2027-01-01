# Recherche et IA

Les outils IA parlent à **Ollama** par défaut (`http://localhost:11434`). Un
endpoint compatible OpenAI s'active par `--provider openai` et `--base-url`.
Le cloud n'est jamais implicite : sans configuration explicite, rien ne sort de
la machine.

## `ai prompt` — socle générique

```bash
tbx ai prompt --no-cache --print-request 'Résume ce texte'
tbx ai prompt -f notes.md --schema schema.json --cache 'Extraire les champs'
```

| Option | Effet |
|---|---|
| `-f, --file` | Ajoute un fichier comme contexte étiqueté (répétable) |
| `--system`, `--role` | Instructions système et rôle |
| `--template` | Fichier avec `{{input}}`, `{{files}}`, `{{prompt}}` |
| `--schema` | Schéma JSON (fichier ou JSON inline) pour la réponse |
| `--cache`, `--no-cache`, `--cache-db` | Cache SQLite (actif par défaut) |
| `--print-request` | Affiche la requête sans appeler le provider |
| `--provider`, `--model`, `--base-url`, `--timeout` | Configuration du provider |
| `--local-only` | Refuse toute URL non locale |

## `ai chat` — conversation avec historique local

```bash
tbx ai chat --session revue
tbx ai chat --session revue --system 'Tu es un relecteur bienveillant'
printf 'Question 1\nQuestion 2\n' | tbx ai chat --session import
```

- Session persistée dans `.tbx/ai.sqlite` (`--log` pour changer), reprise avec
  `--session` ou `--continue`.
- En mode piped, chaque ligne stdin est un tour de conversation.
- `--files` attache des fichiers au premier tour ; `--max-turns` borne le mode
  interactif.

## `ai check` — diagnostic du provider

```bash
tbx ai check --provider ollama
tbx ai check --chat --image --embed --tools
tbx ai check --json --local-only
```

Vérifie la joignabilité, la liste des modèles et les capacités `chat`,
`image`, `embed`, `tools`. Utile avant de lancer `img alt-text`, `ocr` ou
`search query` en mode embeddings.

## `ai extract` — extraction structurée et vérifiable

```bash
tbx ai extract --preset invoice -o invoice.json --apply invoice.pdf
tbx ai extract --preset contract --schema schema.json --evidence --apply file.docx
tbx ai extract --preset receipt --format csv -o receipts.csv --apply scans/
```

- Presets : `invoice`, `receipt`, `contract` ; `--schema` fournit un schéma
  JSON personnalisé.
- `--evidence` joint preuve (page, citation, offset) à chaque feuille.
- Les contrôles déterministes (totaux, dates, cohérence) marquent les champs
  douteux `needs_review`.
- `--format jsonl|csv`, `--checkpoint` / `--resume`, `--overwrite` et
  `--max-chars` gèrent les lots et documents longs.
- `--apply` est requis pour écrire `--output` et le checkpoint.

## `search` — recherche locale BM25, embeddings, hybride

### Indexation

```bash
tbx search index -r notes/
tbx search index --ext md,txt --db notes.db notes/
tbx search index --no-embeddings -r notes/
tbx search index repo/                     # fichiers suivis à HEAD
tbx search index --git-revision v1.2 repo/
```

- Indexe fichiers, archives, dépôts Git et bases SQLite.
- `--no-embeddings` reste en mode mot-clé, sans appel IA.
- `--db`, `--chunk-size`, `--ext`, `-r` contrôlent l'index.

### Requête

```bash
tbx search query "comment fonctionne l'authentification"
tbx search query --mode keyword --db notes.db "database config"
tbx search query --type pdf --path 'docs/*' --top-k 10 --json "API"
tbx search query --answer "où est configurée la clé API ?"
```

- Modes : hybride (BM25 + embeddings avec fusion RRF), `keyword`, embeddings.
- Filtres : `--type`, `--path`, `--since`, `--top-k`.
- `--answer` demande une réponse IA sourcée à partir des résultats.
- `--mode keyword` ne requiert aucun provider IA ; les embeddings échouent si
  le provider est indisponible.

## Provider : Ollama, OpenAI-compatible et variables

```bash
# Ollama local
ollama serve
ollama pull llama3.2
tbx ai check

# Endpoint compatible OpenAI
tbx ai prompt --provider openai --base-url http://localhost:8000/v1 \
  --model local-model 'Bonjour'
```

Variables : `TBX_AI_PROVIDER`, `TBX_AI_MODEL`, `TBX_AI_BASE_URL`,
`TBX_AI_API_KEY`, `TBX_AI_TIMEOUT`, `OLLAMA_HOST`, `OLLAMA_MODEL`,
`OPENAI_BASE_URL`, `OPENAI_API_KEY`. `tbx` ne télécharge jamais les modèles.

## Garanties IA

- Local par défaut, `--local-only` explicite.
- `--print-request` inspecte exactement ce qui serait envoyé.
- Cache SQLite pour `ai prompt`, checkpoint pour `ai extract` et `meeting`.
- Les sorties IA structurées portent des preuves et un statut de revue : elles
  ne sont pas auto-approuvées.
