# Vue d'ensemble

Chaque outil suit le même contrat : `tbx <outil> [options]`, aide détaillée
avec `tbx <outil> --help`, sortie JSONL uniforme avec `--json`, prévisualisation
par défaut et écriture uniquement avec `--apply`.

| Famille | Page | Commandes |
|---|---|---|
| Fichiers et données | [Fichiers](files.md) | `hash`, `rename`, `dedupe`, `convert`, `checksum`, `archive`, `data` |
| Images et OCR | [Images](images.md) | `img resize`, `img rename-ai`, `img alt-text`, `img optimize`, `img similar`, `ocr` |
| Documents et PDF | [Documents](documents.md) | `doc to-md`, `pdf merge/split/compress/extract/to-img/img-to-pdf/ocr/sanitize`, `einvoice` |
| Médias, réseau et web | [Médias](media.md) | `audio transcribe`, `meeting`, `media fetch`, `web screenshot/linkcheck`, `download`, `serve` |
| Recherche et IA | [IA et recherche](ai.md) | `ai prompt/chat/check/extract`, `search index/query` |
| Automatisation et diagnostic | [Automatisation](automation.md) | `batch`, `doctor`, `schema`, `mcp`, `completions`, `man` |

## Trouver la bonne commande

```bash
tbx --help
tbx img --help
tbx pdf extract --help
tbx schema | jq '.commands[] | {name, summary}'
```

Les pages de ce guide donnent l'essentiel et des exemples ; `--help` reste la
référence exhaustive pour chaque option. `tbx schema` fournit la même chose
sous forme exploitable par un script.

## Règles communes

- **Aperçu par défaut** : une commande qui modifie des fichiers n'écrit qu'avec
  `--apply`. Les suppressions demandent de plus `--yes`.
- **`--dry-run` global gagne** : `tbx --dry-run <commande> --apply` ne modifie
  rien.
- **Pas d'écrasement silencieux** : les conflits sont refusés, sauf avec
  `--overwrite` quand l'outil le propose.
- **JSONL** : avec `--json`, chaque événement est enveloppé de
  `{ok, data, warnings, errors}` ; les codes de sortie restent non nuls en cas
  d'échec.
- **Aide-machine** : `tbx schema` et `tbx mcp serve` exposent les commandes aux
  agents.
