# Automatisation

## 1. Lancer un lot avec reprise

Créez `jobs.jsonl` :

```json
{"args":["hash","--json","Cargo.toml"]}
{"args":["doc","to-md","-o","notes/","--apply","report.pdf"]}
{"tool":"img","file":"photos/","options":["optimize","-o","web/","--apply"]}
```

Puis :

```bash
# Aperçu du plan
tbx batch run jobs.jsonl

# Exécution parallèle
tbx batch run jobs.jsonl --jobs 4 --apply

# Reprendre après interruption : les jobs réussis sont sautés
tbx batch run jobs.jsonl --resume --jobs 4 --apply

# État du checkpoint
tbx batch status .tbx/batch.state
```

- Le manifeste accepte les formes `args`, `command` et
  `tool`/`file`/`options`.
- Les commandes passent en argv direct, jamais par un shell.
- Un job en échec rend le code de sortie non nul ; `--resume` retente les
  échecs.
- `--tbx-bin ./target/debug/tbx` utilise un binaire précis.

## 2. Pipeline JSONL et `jq`

```bash
# Renommage : aperçu puis réel, avec journal
tbx --json rename --replace 'photo-$0' *.jpg > rename-preview.jsonl
jq -c 'select(.ok == false)' rename-preview.jsonl

tbx --json rename --replace 'photo-$0' --apply *.jpg > rename-result.jsonl
jq -r '.data | select(.status == "renamed") | .from + " -> " + .to' \
  rename-result.jsonl

# Vérifier qu'aucune erreur n'a eu lieu
test ! -s <(jq -c 'select(.ok == false)' rename-result.jsonl)
```

Pour traiter le résultat d'une recherche :

```bash
tbx --json search query --mode keyword --top-k 20 'API' \
  | jq -r '.data.results[] | [.score, .path] | @tsv'
```

## 3. Serveur local et vérification d'un site

```bash
# Servir un dossier (SPA + CORS)
tbx serve ./site --spa --cors --port 8080 &
SERVER_PID=$!

# Capturer et vérifier les liens
tbx web screenshot http://127.0.0.1:8080 -o page.png --apply
tbx web linkcheck http://127.0.0.1:8080 --same-domain --anchors

kill "$SERVER_PID"
```

`linkcheck` sort en erreur si un lien est cassé ; `screenshot --full-page` et
`--selector` nécessitent Playwright.

## 4. Télécharger de gros fichiers avec reprise

```bash
tbx download -o downloads/ -j 4 \
  https://example.com/archive1.zip \
  https://example.com/archive2.zip

# Relancer la même commande reprend à partir de la taille locale existante
tbx download -o downloads/ https://example.com/archive1.zip

# Repartir de zéro
tbx download --overwrite -o downloads/ https://example.com/archive1.zip
```

`--dry-run` empêche tout accès réseau et toute écriture.

## 5. Récupérer une vidéo et ses sous-titres

```bash
tbx media fetch "https://exemple.fr/video" -o downloads/ --subtitles --apply
tbx media fetch URL --audio-only --apply
tbx media fetch URL --no-playlist --format "bv*+ba/b" --apply
```

`yt-dlp` doit être installé ; `--yt-dlp-bin` ou `TBX_YTDLP_BIN` permettent de
choisir le binaire. Sans `--apply`, seul l'aperçu est affiché.

## 6. Diagnostic dans un script ou en CI

```bash
tbx doctor --offline --json > doctor.json
jq -e '.data' doctor.json > /dev/null

tbx ai check --json --local-only || echo "IA locale indisponible" >&2
```

`doctor --offline` évite les appels réseau. `schema` peut valider que vos
scripts utilisent des options existantes :

```bash
tbx schema > schema.json
jq -e '.commands[] | select(.name == "hash")' schema.json > /dev/null
```

## 7. Configurer un agent MCP

```json
{
  "mcpServers": {
    "tbx": {
      "command": "tbx",
      "args": ["mcp", "serve", "--readonly", "--allow", "search,doc,checksum"]
    }
  }
}
```

Le serveur communique sur stdio. Pour restreindre les mutations, utilisez
`--readonly` et `--allow`. Les appels sont bornés par `--timeout`.

## 8. Tâches planifiées (cron) — modèle

`tbx` n'embarque pas de planificateur ; utilisez cron, launchd, un timer
systemd ou votre orchestrateur. Exemple cron (tous les jours à 3 h) :

```cron
0 3 * * * cd /srv/tbx-data && /usr/local/bin/tbx batch run jobs.jsonl --resume --apply >> /var/log/tbx-batch.log 2>&1
```

Le checkpoint et l'option `--resume` évitent de recommencer un lot après une
interruption. Surveillez le code de sortie et le journal JSONL pour détecter
les échecs.
