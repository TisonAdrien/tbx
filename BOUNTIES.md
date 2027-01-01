# Bounties et remerciements

tbx est un projet open source : chaque contribution compte, qu'elle prenne la
forme de code, de documentation, de tests, de retours ou d'une idée bien
argumentée. Ce document décrit comment nous remercions les contributeurs et
comment fonctionne le programme de bounties.

## Remerciements

- **Hall of fame** — les contributions sont listées dans
  [CONTRIBUTORS.md](https://github.com/TisonAdrien/tbx/blob/main/CONTRIBUTORS.md),
  généré automatiquement depuis l'historique Git (auteurs et trailers
  `Co-authored-by`).
- **Merci automatique** — chaque pull request fusionnée reçoit un commentaire
  de remerciement via le workflow `.github/workflows/thanks.yml`.
- **Notes de version** — les contributions notables sont mentionnées dans les
  releases.
- **Labels** — `good first issue`, `new tool`, `ai` et `safety` signalent les
  sujets ouverts ; `bounty` identifie les sujets éligibles au programme ci-dessous.

## Programme de bounties

Un **bounty** est une reconnaissance associée à une issue précise :

- un **bounty financé** annonce un montant ou une contrepartie dans l'issue ;
- un **bounty non financé** offre de la visibilité et des remerciements
  (mention dans les releases, le README ou les réseaux du projet).

> Un bounty n'existe que si l'issue porte le label `bounty` **et** qu'un
> mainteneur y a explicitement décrit le périmètre et la récompense. Une issue
> simplement liée à une demande n'est pas un bounty, et le travail commencé sans
> accord préalable n'ouvre pas droit à paiement rétroactif.

La liste courante est consultable via le label GitHub :
<https://github.com/TisonAdrien/tbx/issues?q=label%3Abounty>.

## Comment ça marche

1. **Proposer** — ouvrez une issue (le formulaire « Bounty » est disponible) ou
   utilisez un sujet existant. Décrivez le besoin, les commandes concernées et
   les critères d'acceptation.
2. **Qualifier** — un mainteneur vérifie la pertinence, le périmètre, la
   faisabilité et la sécurité, puis ajoute `bounty` avec la récompense ou la
   mention « remerciements uniquement ».
3. **Réserver** — commentez l'issue pour indiquer que vous souhaitez travailler
   dessus. Évitez le travail en double ; le mainteneur confirme la réservation.
4. **Contribuer** — ouvrez une pull request qui référence l'issue (`Closes #N`)
   et respecte les critères ci-dessous.
5. **Valider** — la PR est relue, testée et fusionnée. Le mainteneur vérifie
   les critères d'acceptation et déclenche la récompense éventuelle.

## Critères d'acceptation

Un bounty est considéré terminé quand :

- le comportement demandé est implémenté, ou la documentation/mission est
  livrée ;
- les tests couvrent le cas nominal et les cas d'erreur importants ;
- `cargo fmt --all -- --check` et
  `cargo clippy --workspace --all-targets -- -D warnings` passent ;
- `cargo test --workspace --all-targets` passe ;
- les garanties de sécurité sont respectées (`--dry-run` gagne, aperçu sans
  `--apply`, suppressions avec `--yes`, pas d'écrasement silencieux) ;
- la documentation est mise à jour (README et/ou `docs/src/`) ;
- le code est de qualité : pas de dépendance lourde obligatoire, erreurs claires,
  pas de `unwrap()` sur une entrée utilisateur en production ;
- la licence MIT est respectée et le contributeur accepte la publication de son
  travail sous cette licence.

Pour les nouvelles commandes, utilisez `scripts/tbx-new-tool` et suivez
`docs/src/contributing/new-tool.md`. Pour l'IA, le provider local reste le
défaut et le cloud exige un opt-in explicite.

## Récompenses

- **Montant financé** — si un montant est annoncé dans l'issue, il est versé
  après fusion et validation. Le mode de paiement est discuté dans l'issue
  (GitHub Sponsors, virement, autre). Les éventuels frais et impôts restent à la
  charge du bénéficiaire.
- **Reconnaissance** — sans financement, le projet remercie publiquement le
  contributeur (CONTRIBUTORS.md, notes de version, réseaux sociaux du projet).
- **Goodies** — possibles si disponibles, annoncés dans l'issue.

Un même travail ne peut pas être rémunéré deux fois. En cas de travail
concurrent sur une même issue, le mainteneur arbitre au vu des contributions
respectives, des délais et de la qualité ; il peut aussi fusionner plusieurs
travaux complémentaires.

## Transparence et sécurité

- Les échanges sur le périmètre et la récompense se font dans l'issue publique,
  sauf pour les vulnérabilités.
- **Ne divulguez pas de vulnérabilité en public** : contactez d'abord le
  mainteneur en privé (ou via les signalements de sécurité GitHub) avant toute
  issue.
- Un mainteneur peut ajuster ou annuler un bounty non réservé s'il devient
  obsolète ; les travaux déjà réservés et annoncés sont honorés dans les
  conditions convenues.
- Les contributions sont publiées sous licence MIT.

## Soutenir le projet

Vous pouvez contribuer sans écrire de code :

- signaler un bug reproductible ou proposer une idée ;
- améliorer la documentation ou le cookbook ;
- ajouter un test, un exemple, une traduction ;
- partager le projet ou devenir sponsor.

Le programme de bounties fonctionne grâce aux contributions et aux sponsors. Si
aucun financement n'est annoncé sur une issue, il s'agit d'un bounty de
remerciement.
