## Résumé

Que fait cette PR et pourquoi ?

Closes #<!-- numéro d'issue -->

## Type de changement

- [ ] Nouvel outil (`new tool`)
- [ ] Amélioration d'un outil existant
- [ ] Correctif (`bug`)
- [ ] Documentation
- [ ] IA (`ai`)
- [ ] Sécurité / sûreté (`safety`)

## Vérifications

- [ ] `cargo fmt --all -- --check`
- [ ] `cargo clippy --workspace --all-targets -- -D warnings`
- [ ] `cargo test --workspace --all-targets`
- [ ] `scripts/test-new-tool.sh` (si le scaffold a changé)
- [ ] `mdbook build docs` (si la documentation a changé)
- [ ] `scripts/update-contributors --check` (si `CONTRIBUTORS.md` a changé)

## Contrat outil et sûreté

- [ ] Sans `--apply`, aucune écriture (aperçu uniquement)
- [ ] `--dry-run` global respecté et prioritaire
- [ ] `--json` émet l'enveloppe `{ok, data, warnings, errors}`
- [ ] Les suppressions exigent `--apply --yes`
- [ ] Pas d'écrasement silencieux ; `--overwrite` explicite si nécessaire
- [ ] Erreurs explicites et code de sortie non nul
- [ ] IA locale par défaut, `--local-only` respecté

## Documentation

- [ ] Page d'outil ajoutée/mise à jour dans `docs/src/tools/`
- [ ] Recette ou exemple ajouté si pertinent
- [ ] README / aide `--help` mis à jour
- [ ] Labels demandés : `new tool`, `ai`, `safety`, `bounty`

## Notes pour la review

Points d'attention, choix de conception, tests manuels effectués.
