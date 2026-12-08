# Mode d'écran de l'hôte : Simple / Double / Recopie — design

Date : 2026-12-08 · Branche de départ : `feat/remote-access` (`fc4de44`)

## Intention

Quand un hôte 2moon **a au moins un écran physique**, le client demande à
l'utilisateur comment l'utiliser pendant le stream, retient la réponse **par
hôte**, et permet de la changer dans le menu des écrans (Ctrl+Alt+Maj+E,
⌃⌥⌘E sur Mac). Aujourd'hui chaque système fait autre chose (Windows éteint les
écrans réels depuis `fc4de44`, macOS et Linux étendent le bureau), sans choix.

Un hôte **sans écran** (headless) n'a pas de question : un seul mode possible,
l'écran virtuel à la taille du client.

## Les trois modes

| Mode | Ce qui est diffusé | Écrans physiques | Résolution du stream |
|---|---|---|---|
| **Simple** | L'écran virtuel 2moon | **Tous éteints** pendant la session, rallumés à la fin (même après plantage de l'hôte) | Celle du client |
| **Double** | L'écran virtuel 2moon, à côté des écrans réels | Allumés, gardent leur mode ; disposition du menu (écran principal, positions) | Celle du client |
| **Recopie** | L'**écran principal** réel de l'hôte, tel quel, sans écran virtuel | Inchangés | **Imposée** : celle de l'écran principal de l'hôte |

Hôte headless = Simple, toujours.

## Objectifs

- Question posée une fois par hôte, à la première connexion à un hôte qui a un
  écran ; choix mémorisé par hôte côté client.
- Choix modifiable dans le menu des écrans ; un changement redémarre le stream
  (comme un changement de résolution aujourd'hui).
- Le stream démarre directement dans le bon mode (pas de flash à la première
  connexion) : le client connaît le mode et, en Recopie, la résolution à
  demander **avant** le lancement.

## Non-objectifs

- Choisir quel écran est recopié quand l'hôte en a plusieurs (toujours le
  principal).
- Changer la fréquence de l'écran réel en Recopie : on garde son mode tel quel.
- Clients tiers (Moonlight) : ils gardent le comportement par défaut de l'hôte.

## Anti-objectifs

- Laisser un écran physique éteint après la session, ou après un plantage une
  fois l'hôte redémarré.
- Casser les hôtes headless (KDE sans sortie, Mac mini sans écran, VDD seul).
- Perdre la disposition déjà mémorisée (`SavedLayout`) des utilisateurs actuels.

## Approches considérées

1. **Avant le lancement (retenue).** L'hôte publie ses écrans physiques avant la
   session ; le client pose la question puis envoie le mode au lancement.
   Protocole touché des deux côtés, mais démarrage unique sans flash, et la
   résolution de Recopie est connue d'avance.
2. **Pendant la session.** Démarrer en Double, lire `/2moon/displays`, demander,
   puis changer. Moins de code hôte, mais flash et redémarrage du stream à la
   première connexion (systématique en Recopie). Écartée.

macOS, « Simple » :

- **Fonction privée `CGSConfigureDisplayEnabled` avec repli (retenue).** Éteint
  vraiment les écrans réels ; Apple peut la casser : on vérifie le résultat et,
  en cas d'échec, on se replie sur la recopie des écrans réels sur l'écran 2moon
  (`CGConfigureDisplayMirrorOfDisplay`, déjà utilisé), avec un avertissement
  dans le journal.
- Recopie seule (écran réel allumé, même image) : sûr mais pas vraiment
  « simple écran ». Gardée seulement comme repli.

## Design

### Protocole

- **Hôte → client, avant session** : `/serverinfo` gagne deux champs 2moon
  (ignorés par Moonlight) :
  - `MoonPhysicalScreens` : nombre d'écrans physiques actifs (0 = headless).
    L'écran virtuel 2moon d'une session en cours n'est **pas** compté.
  - `MoonMainScreen` : `LxH@Hz` de l'écran principal physique (absent si 0).
  Champs donnés aux clients appairés seulement (comme `MoonRemoteId`).
- **Client → hôte, au lancement** : paramètre `2moonScreen=simple|double|copy`
  dans `/launch` et `/resume`, à la place de `2moonMirror` (que le client
  n'envoie plus ; l'hôte l'ignore désormais).
  Absent (vieux client, Moonlight) : comportement actuel de chaque système
  (Windows = Simple depuis `fc4de44`, macOS/Linux = Double).
- `/2moon/displays` (Layout) gagne `mode` : le mode réellement appliqué
  (`simple|double|copy`), pour que le menu l'affiche et sache si un repli a eu
  lieu (`simple_fallback: bool` pour le repli macOS).

### Côté hôte

`StreamParams`/`LaunchSession` : `mirror_host_screen: bool` remplacé par
`screen_mode: ScreenMode { Default, Simple, Double, Copy }`.

Dans `start_stream`, avec « Résolution native » active :

- **Copy** : pas d'écran virtuel, pas de changement de mode ; on capture
  l'écran principal tel quel (`display::apply` n'est pas appelé ; Linux :
  `virtual_kind = None`). Si le client demande une autre taille, l'image est
  mise à l'échelle comme aujourd'hui sans « Résolution native ».
- **Simple** : écran virtuel à la taille du client, puis tous les écrans réels
  éteints ; disposition d'origine restaurée à la fin de session et au démarrage
  de l'hôte (`startup_cleanup`).
- **Double** : écran virtuel à côté des écrans réels, qui restent allumés.
  Le client réapplique ensuite la disposition mémorisée (mécanisme actuel
  `restore_display_layout`).
- Hôte sans écran physique : le mode reçu est ignoré, Simple.

Par système :

- **Windows** : Simple = `only_display` actuel (`fc4de44`). Double = VDD activé
  sans éteindre les autres (étendre le bureau, sans `only_display`). Copy =
  le chemin existant « l'écran a déjà la taille demandée » (pas de VDD), quelle
  que soit la taille demandée. Comptage : écrans attachés au bureau hors VDD.
- **macOS** : Simple = création de l'écran virtuel (processus enfant actuel)
  puis, dans l'enfant, `CGSConfigureDisplayEnabled(cfg, id, false)` sur chaque
  écran réel ; vérifier ensuite qu'ils ne sont plus actifs, sinon repli recopie.
  La fin du processus enfant rallume les écrans (CoreGraphics remet la config
  de session ; à vérifier, sinon les réactiver explicitement avant de détruire
  l'écran virtuel). Double = « keep » actuel. Comptage : écrans en ligne hors
  écran virtuel 2moon.
- **KDE** : Simple = `kscreen-doctor output.<nom>.disable` pour chaque sortie
  réelle après création de la sortie virtuelle ; `enable` à la fin. Double =
  actuel.
- **GNOME** : Simple = `ApplyMonitorsConfig` avec la seule sortie virtuelle dans
  la config logique (méthode temporaire, non persistée) ; Mutter revient à la
  config enregistrée à la fin. Double = actuel.
- **Sway/Hyprland/X11** : pas d'écran virtuel aujourd'hui ; Simple et Double se
  comportent comme maintenant (changement de mode de l'écran), Copy = pas de
  changement de mode.

### Côté client

- `Settings.display_modes: BTreeMap<String /*clé hôte*/, ScreenMode>`
  (stocké à côté de `display_layouts`).
- Au lancement d'un stream vers un hôte 2moon : lire `MoonPhysicalScreens`.
  - 0 → pas de question, `2moonScreen=simple`.
  - ≥ 1 et pas de choix mémorisé → fenêtre de choix (3 boutons + une phrase
    d'explication chacun), puis mémoriser et lancer.
  - ≥ 1 et choix mémorisé → lancer directement.
- **Recopie** : la résolution demandée est `MoonMainScreen` (taille ; la
  fréquence reste celle choisie par le client, plafonnée par l'écran) ; dans
  le menu, le réglage « Résolution » est grisé avec la mention « Imposée par
  l'écran de l'hôte (LxH) ». « Format d'image » grisé aussi.
- **Menu des écrans** : un sélecteur à 3 choix « Écran de l'hôte :
  Simple / Double / Recopie » remplace l'interrupteur « Recopie écran ».
  « Être écran principal » et le schéma de placement ne s'affichent qu'en
  Double. Changer de mode : mémoriser, puis redémarrer le stream (« Le stream
  redémarre (quelques secondes). »).
- Hôte headless : sélecteur caché (ou affiché « Simple — l'hôte n'a pas
  d'écran »).
- Le champ `mirror` de `SavedLayout` n'est plus utilisé pour l'interrupteur ;
  `restore_display_layout` n'agit qu'en Double.

## Précisions (relecture)

- **Écrans comptés hors session** (décision de Claude) : `MoonPhysicalScreens`
  et `MoonMainScreen` décrivent les écrans réels **tels qu'avant la session**.
  L'hôte les relève au début de chaque session (avant de créer l'écran virtuel ou
  d'éteindre quoi que ce soit) et sert ce relevé tant qu'une session tourne.
  Sinon, en Simple, l'hôte paraîtrait headless (0 écran allumé) au redémarrage
  du stream, et on ne pourrait plus quitter Simple.
- **« Résolution native » coupée sur l'hôte** (décision de Claude) : l'hôte
  n'envoie pas les deux champs. Le client ne pose pas la question, n'affiche pas
  le sélecteur et n'envoie pas `2moonScreen`. On garde le comportement
  d'aujourd'hui : le vrai écran est mis à l'échelle.
- **Taille en Recopie** (décision de Claude) : `MoonMainScreen` est en **pixels**
  réels, c'est-à-dire la taille de capture, sans mise à l'échelle. Si elle dépasse
  ce que l'encodeur de l'hôte accepte pour le codec, l'hôte annonce la plus grande
  taille de même format d'image qui passe, et l'image est réduite à la capture.
  Le client ne plafonne pas lui-même.
- **Ancien interrupteur « Recopie écran »** (décision de Claude) : rien n'est
  migré. Chaque hôte reçoit la question à la première connexion. L'argument
  `mirror` de `set_layout` reste en interne pour le repli macOS, mais il n'est
  plus proposé dans le menu.
- **Windows, Simple, écran déjà à la bonne taille** (décision de Claude) : on
  garde le raccourci de `fc4de44` (diffuser l'écran réel sans VDD) seulement
  s'il n'y a **qu'un** écran physique. Avec plusieurs écrans : VDD, et tous les
  écrans réels éteints.

- **Plantage en Simple** (décision de Rémy) : pas de chien de garde. Les écrans
  sont rallumés quand l'hôte redémarre (`startup_cleanup` étendu à macOS, KDE et
  GNOME : l'hôte note sur disque les écrans qu'il a éteints, puis les rallume au
  démarrage). Il faut vérifier sur GNOME et macOS si le système les rallume déjà
  tout seul quand l'écran virtuel disparaît.

## Laissé au constructeur

- Libellés exacts et texte de la fenêtre de choix.
- Comment détecter la fin d'effet de `CGSConfigureDisplayEnabled` (sondage des
  écrans actifs avec délai, comme `wait_for`).
- Ordre exact des appels KDE/GNOME (créer la sortie virtuelle puis éteindre).
