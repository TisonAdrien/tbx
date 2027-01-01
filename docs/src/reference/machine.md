# Découverte machine (schema, MCP)

Deux interfaces permettent à un script ou à un agent de découvrir et d'appeler
`tbx` sans parser l'aide humaine : `tbx schema` et `tbx mcp serve`.

## `tbx schema`

```bash
tbx schema > tbx-schema.json
tbx schema | jq '.commands[] | {name, about}'
```

Le manifeste JSON décrit les commandes, sous-commandes, arguments, options et
leurs métadonnées. Il est déterministe et ne nécessite aucun provider IA.

Exemple de consommation :

```bash
tbx schema | jq -r '.commands[] | select(.name == "pdf") | .subcommands[].name'
tbx schema | jq '.commands[] | select(.name == "rename") | .options'
```

Les champs exacts sont ceux exposés par le binaire installé : pour un script
robuste, lisez le schéma plutôt que de coder les options en dur.

## `tbx mcp serve`

```bash
tbx mcp serve
tbx mcp serve --allow search,doc --readonly
```

- Transport : **stdio**, une requête JSON-RPC par ligne.
- Méthodes : `initialize`, `tools/list`, `tools/call`.
- Par défaut, expose `search`, `doc`, `doctor`, `schema`, `checksum`, `data` et
  `web`. `--allow search,doc` restreint cette liste.
- `--readonly` refuse les options de sortie et les sous-commandes destructrices
  (équivalent d'un `--apply` interdit).
- `--timeout` borne chaque appel.
- Les paramètres sont passés en **argv**, sans shell : pas d'injection shell.

Exemple de configuration d'un client MCP :

```json
{
  "mcpServers": {
    "tbx": {
      "command": "tbx",
      "args": ["mcp", "serve", "--readonly", "--allow", "search,doc"]
    }
  }
}
```

## JSONL pour les humains et les scripts

Avec `--json`, chaque événement est enveloppé :

```json
{"ok":true,"data":{"path":"a.txt","status":"planned"},"warnings":[],"errors":[]}
```

- Traitez ligne par ligne (JSONL), pas comme un unique tableau JSON.
- Vérifiez `ok` et le code de sortie ; `warnings` peut contenir des informations
  utiles sans échec.
- Utilisez `--dry-run` pour explorer les arguments sans écrire.

## Boucle recommandée pour un agent

1. `tbx schema` ou `tools/list` pour découvrir la commande et ses options.
2. Appel en **aperçu** (`--json`, sans `--apply`) et lecture des événements.
3. Validation des chemins, des conflits et des paramètres de sûreté.
4. Appel réel avec `--apply` uniquement si l'utilisateur l'a demandé.
5. Vérification post-exécution (fichiers, `checksum`, `doctor`).

## Limites

- `schema` décrit la ligne de commande, pas la sémantique métier de chaque
  option ; l'aide et le guide restent la référence.
- `mcp serve` n'est pas un serveur réseau : il communique sur stdio et s'arrête
  lorsque le client se déconnecte.
- Le mode `--readonly` limite les mutations mais ne remplace pas une politique
  de permissions au niveau du système d'exploitation.
- Les commandes IA peuvent contacter un provider ; utilisez `--local-only` ou
  n'exposez pas les outils IA en MCP pour un usage strictement hors ligne.
