# Flags globaux et JSONL

Les flags globaux se placent avant ou après la sous-commande selon clap, mais
l'usage recommandé est avant :

```bash
tbx --dry-run rename --replace 'x-$0' *.jpg
tbx --json hash ./file.txt
tbx -q hash ./file.txt
tbx -v --json doctor
```

| Flag | Effet |
|---|---|
| `--dry-run` | Aucune écriture, aucun déplacement, aucune suppression ; toujours prioritaire sur `--apply` |
| `-q, --quiet` | Supprime les sorties non-erreur |
| `-v, --verbose` | Détails sur stderr |
| `--json` | Sortie JSONL machine-readable |
| `--continue-on-error` | Continue sur un fichier en erreur quand l'outil le supporte |
| `-h, --help` | Aide de la commande ou sous-commande |
| `-V, --version` | Version |

## Enveloppe JSONL

Avec `--json`, chaque événement métier (fichier, groupe, requête, URL) est une
ligne JSON enveloppée de façon uniforme :

```json
{"ok":true,"data":{"path":"Cargo.toml","hash":"…","algo":"blake3"},"warnings":[],"errors":[]}
```

- `ok` vaut `true` si l'événement a réussi, `false` en cas d'échec.
- `data` contient l'événement métier ; sa forme dépend de l'outil.
- `warnings` et `errors` sont des tableaux de chaînes.
- En cas d'échec global, le code de sortie est non nul.
- Aucun message humain n'est mélangé au JSONL ; les diagnostics restent sur
  stderr.

```bash
tbx --json rename --replace 'photo-$0' *.jpg | jq -c 'select(.ok | not)'
tbx --json hash Cargo.toml | jq '.data.hash'
tbx --json search query --mode keyword "API" | jq '.data.results'
```

### Exceptions documentées

- `convert --to json` sans global `--json` imprime le **document JSON** converti.
  Avec le global `--json`, la commande émet le rapport JSONL.
- `search query` en mode texte humain affiche des résultats ; avec `--json`, le
  rapport JSONL contient les résultats.
- Les commandes qui streament des données (par exemple `doc to-md` vers stdout)
  restent lisibles ; lisez leur aide pour le comportement en `--json`.

## Codes de sortie

| Code | Signification |
|---|---|
| `0` | Succès complet |
| non nul | Au moins une erreur empêche le succès |

Quand un outil traite plusieurs fichiers, une erreur sur un fichier est
signalée dans `errors` (ou un événement JSON) et le code de sortie reflète
l'échec. `--continue-on-error` permet de poursuivre les fichiers suivants dans
les outils qui l'exposent.

## Flux et redirection

- Sortie humaine : stdout.
- Diagnostics et progression : stderr (visible avec `-v`).
- Pour capturer proprement un résultat : `--json` et `jq`, ou `-q` pour réduire
  le bruit.
- Les commandes d'écriture ne touchent aux fichiers qu'avec `--apply` ; les
  pipes ne contournent jamais cette règle.

## Variables d'environnement utiles

| Variable | Rôle |
|---|---|
| `TBX_AI_PROVIDER` | Provider IA (`ollama` ou `openai`) |
| `TBX_AI_MODEL`, `TBX_AI_BASE_URL`, `TBX_AI_API_KEY` | Modèle, endpoint et clé |
| `TBX_AI_TIMEOUT` | Timeout IA en secondes |
| `OLLAMA_HOST`, `OLLAMA_MODEL` | Configuration Ollama |
| `OPENAI_BASE_URL`, `OPENAI_API_KEY` | Endpoint compatible OpenAI |
| `TBX_CWEBP` | Chemin du binaire `cwebp` |
| `TBX_WHISPER_BIN`, `TBX_WHISPER_MODEL` | Whisper |
| `TBX_YTDLP_BIN` | `yt-dlp` |

Les options en ligne de commande ont priorité sur les variables.
