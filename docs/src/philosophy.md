# Philosophie et garanties

## Les principes

1. **Un seul binaire, des outils composables.** Pas de plugins avant ~20
   outils ; chaque commande a un contrat commun et une sortie scriptable.
2. **Sûr par défaut.** Les actions destructives exigent `--apply` ; les
   suppressions exigent `--apply --yes`. `--dry-run` a toujours priorité.
   Les destructions sont des déplacements quand c'est possible, jamais une
   suppression silencieuse.
3. **Local-first pour l'IA.** Ollama par défaut ; le cloud est un opt-in
   explicite. Les modèles ne sont jamais téléchargés par `tbx`.
4. **Déterministe d'abord, IA ensuite.** Ce qui peut être vérifié sans modèle
   (hash, schéma, SQL, contrôles) l'est. L'IA propose, l'humain confirme.
5. **Sortie uniforme.** `--json` émet du JSONL enveloppé
   `{ok, data, warnings, errors}` ; les messages humains ne polluent jamais
   le flux JSON.
6. **Les noms réels comptent.** Espaces, accents, emojis et chemins Windows
   font partie des cas de test.

## Le contrat d'un outil

Un outil `tbx` est un module de `tbx-tools` qui implémente
`tbx_core::Tool` :

```rust
fn name(&self) -> &'static str;
fn description(&self) -> &'static str;
fn run(&self, ctx: &Context) -> anyhow::Result<()>;
```

Il doit :

- respecter `Context::dry_run` via `ctx.dry()` ou une branche explicite ;
- produire un aperçu sans `--apply` si l'outil écrit ;
- utiliser `ctx.say` / `ctx.detail` plutôt que `println!` direct pour le texte ;
- émettre `json_ok` / `json_error` par événement en mode `--json` ;
- renvoyer une erreur claire (code de sortie non nul) en cas d'échec ;
- rester testable : un test unitaire au minimum, avec des fixtures temporaires.

## Modèle de sûreté

| Situation | Comportement |
|---|---|
| Sans `--apply` | Aperçu, aucune écriture |
| `--apply` | Écriture / déplacement effectifs |
| `--dry-run` (global) | Aucune écriture, même avec `--apply` |
| Cible existante | Conflit, sauf avec `--overwrite` |
| Suppression | `--delete` exige aussi `--yes` |
| Collision de noms | Suffixe `-1`, `-2`, … (jamais d'écrasement silencieux) |
| Archive hostile | Refus des chemins absolus, `..`, liens et bombes |
| Erreur sur un fichier | Signalée ; `--continue-on-error` continue si l'outil le supporte |

Voir [Sécurité et dry-run](reference/safety.md) pour le détail.

## Conventions de sortie

- Texte humain sur **stdout** en mode normal, diagnostics sur **stderr** (`-v`).
- En `--json`, **un objet JSONL par événement métier** (fichier, groupe,
  requête, URL) — voir [Flags globaux et JSONL](reference/global-flags.md).
- Code de sortie **0** si tout va bien, **non nul** si au moins une erreur
  empêche le succès.

## Anti-objectifs

- Pas de TUI/GUI tant que le CLI n'est pas solide.
- Pas de wrapper IA générique qui recopie `mods` ou `llm` : l'IA sert des
  tâches vérifiables (preuves, schémas, contrôles, relecture).
- Pas de dépendance lourde non optionnelle (Whisper, navigateur, ffmpeg).
- Pas de plugins ni de sur-design de `tbx-core` avant que le besoin soit réel.
