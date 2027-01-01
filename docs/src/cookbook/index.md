# Cookbook

Des recettes complètes et copiables pour les tâches courantes. Chaque recette
suit le même rythme : **aperçu**, vérification, puis **`--apply`**.

## Règles de lecture

- Les commandes sont données pour un shell POSIX (bash/zsh). Sur Windows,
  adaptez les chemins et utilisez PowerShell pour les redirections.
- `--apply` est volontairement séparé de l'aperçu : lisez d'abord la sortie,
  puis relancez la même commande avec `--apply`.
- Prévisualisez avec `--json` et `jq` quand vous filtrez.
- Les recettes IA supposent Ollama lancé avec un modèle installé ; remplacez le
  modèle par celui que vous avez (`ollama list`).
- Les binaires externes (Whisper, poppler, yt-dlp, Chromium, pandoc, age,
  zstd) sont optionnels et doivent être installés pour les recettes concernées.

## Index

| Recette | Page |
|---|---|
| Nettoyer et dédoublonner des fichiers | [Fichiers](files.md) |
| Préparer une galerie web et des alt text | [Images](images.md) |
| PDF scannés, factures, comptes rendus | [Documents](documents.md) |
| IA locale, extraction, recherche, réunion | [IA locale](ai.md) |
| Lots, serveur local, téléchargements, CI | [Automatisation](automation.md) |

## Vérifier son environnement avant une recette

```bash
tbx doctor
tbx ai check
```

`tbx doctor` liste les binaires optionnels et les index locaux ; `tbx ai check`
teste le provider par défaut et les capacités (`chat`, `image`, `embed`,
`tools`).
