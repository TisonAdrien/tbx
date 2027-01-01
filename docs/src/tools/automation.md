# Automatisation et diagnostic

## `batch` — travaux reprenables

```bash
tbx batch run jobs.jsonl
tbx batch run jobs.jsonl --jobs 4 --apply
tbx batch run jobs.jsonl --resume --apply
tbx batch status .tbx/batch.state
```

Le manifeste est un fichier JSONL avec des formes `args`, `command` ou
`tool`/`file`/`options`, par exemple :

```json
{"args":["hash","--json","Cargo.toml"]}
{"tool":"doc","file":"report.pdf","options":["to-md","-o","out/","--apply"]}
```

- Sans `--apply`, seul le plan est affiché.
- `--jobs` règle le parallélisme ; retries et timeouts sont configurés par job
  ou par lot.
- Le checkpoint est atomique ; `--resume` ignore les jobs réussis et retente
  les échecs.
- Les commandes sont exécutées en argv direct, jamais via un shell.
- `--tbx-bin` pointe vers le binaire à utiliser (utile en développement).

## `doctor` — diagnostic de l'environnement

```bash
tbx doctor
tbx doctor --offline
tbx --json doctor
```

Détecte les binaires externes (Whisper, Tesseract, poppler, `yt-dlp`,
navigateurs, `age`, `zstd`, `git`, `pandoc`…), l'espace disque, les variables
d'environnement et les index locaux. `--offline` coupe les vérifications
réseau ; `--json` donne un rapport complet ; `--provider`, `--model`,
`--base-url`, `--chat`, `--image`, `--embed`, `--tools` ciblent l'IA.

## `schema` — manifeste machine-readable

```bash
tbx schema
tbx schema | jq '.commands[] | {name, about}'
```

Produit un JSON décrivant commandes, sous-commandes, arguments et options. À
utiliser pour générer de la documentation, des complétions ou des appels depuis
un agent. Voir [Découverte machine](../reference/machine.md).

## `mcp` — serveur Model Context Protocol

```bash
tbx mcp serve
tbx mcp serve --allow search,doc --readonly
```

Implémente MCP sur stdio : `initialize`, `tools/list`, `tools/call`. Par défaut,
`search`, `doc`, `doctor`, `schema`, `checksum`, `data` et `web` sont exposés.
`--allow` restreint la liste, `--readonly` refuse les options de sortie et les
sous-commandes destructrices, `--timeout` borne chaque appel. Les paramètres
sont passés en argv, sans shell.

## `completions` et `man`

```bash
tbx completions bash
tbx completions zsh
tbx completions fish
tbx completions powershell
tbx man
tbx man img resize
```

Les pages de manuel reprennent l'aide clap ; les complétions peuvent être
rechargées dans le shell courant.

## Boucles shell et planification

Pour les tâches répétées, préférez les commandes idempotentes et le
`--json` pour le contrôle d'erreur :

```bash
tbx --json rename --replace 'photo-$0' --apply *.jpg > /tmp/rename.jsonl || {
  echo "échec du renommage" >&2; exit 1;
}

for f in *.pdf; do
  tbx --json doc to-md "$f" -o notes/ --apply || exit 1
done
```

- Ne masquez pas les codes de sortie : une commande en échec renvoie un code
  non nul.
- Utilisez `--dry-run` dans les scripts de test pour vérifier les arguments.
- Pour une file de travaux durable, `tbx batch` avec checkpoint vaut mieux
  qu'une boucle shell qui repart de zéro.

## Découverte des binaires et variables

```bash
tbx doctor --json | jq '.data.tools'
tbx doctor --json | jq '.data.environment'
```

Le format exact du rapport est stable dans le temps ; `--offline` évite les
requêtes réseau pendant la collecte.
