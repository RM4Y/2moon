2moon Host pour Windows
=======================

2moon Host diffuse l'écran, le son et les jeux de ce PC vers le client 2moon.
Il tourne en service Windows ("2moon") qui démarre avec
l'ordinateur et suit la session ouverte.

Premiers pas
------------
1. Ouvrez l'application 2moon sur ce PC : tant que l'hôte n'a pas de compte,
   elle s'ouvre en mode Hôte et propose de le créer (identifiant et mot de
   passe). Le panneau web (« Administration 2moon ») n'est plus nécessaire
   pour ça ; il reste utile depuis un autre appareil.
2. Sur l'appareil client, ajoutez cet hôte (il est détecté sur le réseau
   local) et entrez le code PIN affiché dans le panneau d'administration.
3. Lancez « Desktop » ou une application ajoutée dans le panneau.

Encodage vidéo : NVIDIA (NVENC), AMD (AMF) ou Intel (Quick Sync), choisi
automatiquement ; à défaut, encodage logiciel H.264.

Manettes : nécessitent le pilote ViGEmBus (proposé par l'installateur).

Micro des clients (chat vocal) : nécessite le câble audio virtuel VB-CABLE,
proposé par l'installateur. VB-CABLE est un logiciel de VB-Audio
(www.vb-cable.com), distribué en donationware : toute participation est la
bienvenue. Pendant le stream, « CABLE Output » devient le micro par défaut,
puis l'ancien micro est rétabli. Un redémarrage termine son installation.

Écran virtuel : le Virtual Display Driver (github.com/VirtualDrivers, licence
MIT, signé par SignPath Foundation), proposé par l'installateur. Pendant une
session, l'hôte l'allume à la résolution et à la fréquence exactes du client,
en fait l'écran principal, puis l'éteint et remet les écrans comme avant.
Ses réglages sont dans C:\VirtualDisplayDriver ; l'hôte les rétablit aussi.
Sans lui, l'hôte prend un mode de l'écran réel, sinon l'image est mise à
l'échelle.

Fichiers
--------
- Configuration, appairages : C:\ProgramData\2moon (accès SYSTEM et
  administrateurs uniquement)
- Journaux : C:\ProgramData\2moon\logs (host.log, service.log)
- Options avancées de l'hôte : C:\ProgramData\2moon\host-args.txt, une option
  par ligne (par exemple « --output » puis « DISPLAY2 » pour un autre écran),
  puis redémarrez le service 2moon.

Ports utilisés : TCP 47984, 47989, 47990 (administration), 48010 ;
UDP 47998 à 48000. Un seul hôte de streaming peut les utiliser à la fois.

Pare-feu : l'hôte n'est joignable que depuis les réseaux privés (domicile,
travail). Si le client ne trouve pas l'hôte, vérifiez dans Paramètres >
Réseau et Internet que votre réseau est « Privé », ou réinstallez en cochant
« Autoriser sur les réseaux publics ».

Licence : GPL 3.0 ou ultérieure (LICENSE.txt). Bibliothèques incluses :
voir le dossier LICENSES.
