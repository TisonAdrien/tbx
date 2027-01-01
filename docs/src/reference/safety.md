# Sécurité et dry-run

`tbx` est conçu pour qu'une commande copiée depuis ce guide ne détruise rien
par accident. Les règles ci-dessous sont transverses ; `tbx <outil> --help`
précise celles applicables à un outil.

## Les quatre modes

| Mode | Effet |
|---|---|
| **Aperçu** (défaut) | Montre ce qui serait fait ; aucune écriture |
| **`--apply`** | Exécute réellement l'action |
| **`--dry-run`** (global) | Simule, même si `--apply` est présent |
| **`--json`** | Change uniquement le format de sortie, pas les garanties |

```bash
tbx rename --replace 'x-$0' *.jpg            # aperçu
tbx rename --replace 'x-$0' --apply *.jpg    # réel
tbx --dry-run rename --replace 'x-$0' --apply *.jpg   # aperçu, prioritaire
```

`--dry-run` gagne toujours : un script qui propage `--dry-run` global ne
modifie rien.

## Écrasement et conflits

- Une cible qui existe déjà est un **conflit** : la commande refuse d'écraser,
  sauf si l'outil expose `--overwrite` et que vous le passez.
- Les renommages en collision sont suffixés (`-1`, `-2`, …) quand l'outil le
  permet, ou refusés explicitement, mais jamais écrasés silencieusement.
- `img resize` sans `-o` remplace l'image sur place avec `--apply` ; c'est le
  mode par défaut du redimensionnement, donc vérifiez l'aperçu.
- `convert -o`, `doc to-md -o`, `pdf * -o` exigent `--apply` pour écrire.

## Suppressions

`--delete` exige à la fois `--apply` et `--yes` :

```bash
tbx dedupe --delete --yes --apply photos/
tbx dedupe --delete --yes photos/       # aperçu : pas de --apply
```

Sans `--yes`, la suppression ne s'exécute pas. Préférez `--move-to` quand la
récupérabilité compte.

## Déplacements et sauvegardes

- Les actions destructives sont des déplacements quand c'est possible.
- `checksum`, `archive` et `batch` permettent de vérifier ou reprendre.
- Les archives sont traitées comme des entrées **non fiables** : chemins
  absolus, `..`, liens symboliques et bombes sont refusés à l'extraction.
- Les écritures passent par un fichier temporaire puis un renommage atomique
  lorsque le format le permet.

## Audio, IA et réseau

- Les outils IA sont en lecture seule sur le disque (sauf `meeting`, qui écrit
  explicitement `-o`/`--srt` avec `--apply`).
- Ollama local est le provider par défaut. `--local-only` refuse toute URL non
  locale (`localhost`, `127.0.0.1`, `::1`) ; c'est le garde-fou pour un
  traitement confidentiel.
- `--print-request` affiche la requête exacte avant tout appel.
- `download --dry-run`, `media fetch` sans `--apply`, `web screenshot` sans
  `--apply` n'accèdent pas au réseau ou n'écrivent pas la sortie.
- `meeting`, `ai extract` et `search index` écrivent des checkpoints, caches ou
  index uniquement aux emplacements prévus (ou avec `--apply` quand requis).

## Bonnes pratiques

1. **Aperçu d'abord**, `--apply` ensuite ; gardez la commande d'aperçu et la
   commande réelle côte à côte.
2. Pour les lots, utilisez `--json` et filtrez les erreurs avant d'appliquer,
   ou `tbx batch` avec checkpoint.
3. Sauvegardez (`archive create`, `checksum create`) avant une opération
   massive irréversible.
4. Travaillez sur une copie ou dans un dossier de sortie (`-o`) pour les
   traitements d'images et de PDF.
5. En environnement partagé, forcez `--local-only` et ne commitez pas les
   caches `.tbx/`.

## Ce que `tbx` ne fait pas

- Il n'efface pas de manière sécurisée (pas de réécriture physique du disque).
- Il ne remplace pas une sauvegarde ni une politique de rétention.
- Il ne télécharge pas de modèles IA.
- Il ne garantit pas le résultat d'un outil externe (Whisper, yt-dlp,
  navigateur) au-delà de son code de sortie.
