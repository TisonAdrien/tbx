# IA locale

## 1. Vérifier Ollama et le modèle

```bash
ollama serve &
ollama pull llama3.2
ollama pull llava          # pour les images

tbx ai check
tbx ai check --chat --image --embed --tools
```

`ai check` affiche la joignabilité, les modèles visibles et les capacités. Pour
un endpoint compatible OpenAI :

```bash
tbx ai check --provider openai --base-url http://localhost:8000/v1
```

Aucun modèle n'est téléchargé par `tbx` ; tout passe par Ollama ou votre
serveur.

## 2. Résumer ou réécrire un document

```bash
tbx ai prompt -f notes.md \
  'Résume ce document en cinq points clés, en français'

# Voir exactement la requête avant l'appel
tbx ai prompt --no-cache --print-request -f notes.md 'Résume ce texte'

# Avec instructions système
tbx ai prompt --system 'Tu es relecteur technique.' \
  -f notes.md 'Liste les ambiguïtés, sans réécrire.'
```

Options utiles : `--model`, `--provider`, `--base-url`, `--timeout`,
`--temperature`, `--max-tokens`. Le cache SQLite est activé par défaut ;
utilisez `--no-cache` pour forcer un nouvel appel.

## 3. Réponse structurée avec un schéma

```bash
tbx ai prompt -f invoice.txt --schema schema.json --cache \
  'Extrais les champs demandés par le schéma'
```

Le schéma peut être un chemin ou un JSON inline commençant par `{`. `tbx` ne
valide pas votre schéma au-delà de ce que le provider accepte ; préférez
`ai extract` pour des preuves et des contrôles déterministes.

## 4. Extraire des données avec reprise et revue

```bash
tbx ai extract --preset invoice --evidence \
  -o invoices.json --apply factures/

# Reprendre les documents non terminés
tbx ai extract --preset invoice --evidence \
  --checkpoint .tbx/invoices.state --resume \
  -o invoices.json --apply factures/

# Revue manuelle : forcer tous les résultats en needs_review
tbx ai extract --preset receipt --review \
  -o receipts.jsonl --apply tickets/
```

Sortie CSV possible :

```bash
tbx ai extract --preset invoice --format csv \
  -o factures.csv --apply factures/
```

Chaque feuille peut porter une preuve (page, citation, offset) ; les contrôles
déterministes signalent les champs à revoir. Corrigez l'entrée JSON avant
d'utiliser `einvoice export` ou une autre automatisation.

## 5. Recherche locale : mot-clé, sémantique et hybride

```bash
# Construire un index sur des notes Markdown
tbx search index -r notes/

# Requête hybride (BM25 + embeddings, fusion RRF)
tbx search query "comment renouveler un abonnement"

# Sans provider IA : mode mot-clé uniquement
tbx search query --mode keyword "mentions légales"

# Avec une réponse IA sourcée
tbx search query --answer "où est configurée la clé API ?"

# Filtres
tbx search query --type pdf --path 'docs/*' --top-k 10 "conditions"
```

- `search index --no-embeddings` crée un index mot-clé sans appels IA.
- `--db my.db` cible une base dédiée.
- `--since 2024-01-01` limite par date.
- Les réponses `--answer` s'appuient sur les résultats ; vérifiez les sources
  citées.

## 6. Compte rendu de réunion

```bash
# Transcription + analyse
tbx meeting recording.m4a \
  -o meeting-notes/ \
  --summary --chapters --actions \
  --srt meeting-notes/meeting.srt \
  --apply

# Reprise après interruption
tbx meeting recording.m4a \
  -o meeting-notes/ \
  --checkpoint .tbx/meeting.state --resume \
  --summary --apply
```

- Transcription locale via Whisper (`whisper-cli`/`whisper-cpp`/`whisper`).
- `--summary`, `--chapters`, `--actions` appellent le modèle de langage ;
  `--ai-model`, `--provider` et `--local-only` s'appliquent.
- `--translate en` produit une traduction et un SRT traduit.
- `--diarize` nécessite un moteur optionnel.

## 7. Rester strictement local

```bash
export TBX_AI_PROVIDER=ollama
export TBX_AI_BASE_URL=http://localhost:11434

tbx ai prompt --local-only -f secret.txt 'Résume'
tbx ai extract --local-only --preset contract --apply -o out.json doc.pdf
tbx search query --mode keyword 'mot'
```

`--local-only` refuse les URLs non locales (`localhost`, `127.0.0.1`, `::1`).
Pour les images, contrôlez que le modèle vision est bien installé
(`tbx ai check --image`).

## 8. Inspecter et nettoyer les artefacts IA

```bash
# Requête exacte, sans appel
tbx ai prompt --no-cache --print-request -f notes.md 'Résume'

# Sessions de chat
ls .tbx/
sqlite3 .tbx/ai.sqlite 'select id, updated_at from sessions order by updated_at desc;'

# Cache et checkpoints : supprimez les fichiers inutilisés
rm .tbx/ai-cache.sqlite
```

Ne commitez pas `.tbx/` : il contient les sessions, caches et checkpoints
locaux.
