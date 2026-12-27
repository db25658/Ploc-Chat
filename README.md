<div align="center">

<a href="https://ploc.chat/video/ploc.mp4"><img src="docs/ploc-demo.webp" width="1000" alt="Ploc, une bulle de discussion orange, présente la messagerie en vidéo : clique pour la regarder avec le son"></a>

### Tu te souviens de ce bruit ?

Ploc, c'est la messagerie de 2006, refaite pour aujourd'hui :<br>
tu secoues la fenêtre de tes potes, et personne ne lit tes messages.

[![Dernière version](https://img.shields.io/github/v/release/db25658/Ploc-Chat?label=version&color=ff6d00)](https://github.com/db25658/Ploc-Chat/releases/latest)
![Windows et Android](https://img.shields.io/badge/Windows%20%2B%20Android-0a58d8)
![Chiffré de bout en bout avec MLS](https://img.shields.io/badge/chiffré%20de%20bout%20en%20bout-MLS-3c9a2e)
![Licence AGPL-3.0](https://img.shields.io/badge/licence-AGPL--3.0-b71c1c)

**[Télécharger pour Windows](https://ploc.chat/telecharger/Ploc-setup.exe)** &nbsp;|&nbsp; **[Télécharger pour Android](https://github.com/db25658/Ploc-Chat/releases/latest/download/Ploc-android.apk)** &nbsp;|&nbsp; **[Voir le site](https://ploc.chat)**

</div>

## Comme à l'époque

<table>
<tr>
<td width="50%" valign="top"><img src="site/img/app-wink.webp" alt="Un clin d'œil « Pluie de cœurs » remplit la conversation"><br><b>Le Ploc et les clins d'œil</b><br>Le Ploc secoue la fenêtre de ton ami. Les clins d'œil s'affichent en grand, avec leur son.</td>
<td width="50%" valign="top"><img src="site/img/app-retro.webp" alt="Le mode bureau rétro, avec sa barre des tâches"><br><b>Le bureau rétro</b><br>Un petit bureau à l'ancienne dans l'appli, avec sa barre des tâches et son horloge.</td>
</tr>
</table>

<table>
<tr>
<td width="25%" align="center"><img src="site/img/look-blue.webp" alt="Thème XP bleu"><br>XP bleu</td>
<td width="25%" align="center"><img src="site/img/look-olive.webp" alt="Thème XP olive"><br>XP olive</td>
<td width="25%" align="center"><img src="site/img/look-silver.webp" alt="Thème XP argent"><br>XP argent</td>
<td width="25%" align="center"><img src="site/img/look-seven.webp" alt="Thème Windows 7"><br>Windows 7</td>
</tr>
</table>

Et aussi : pseudos à rallonge, polices et couleurs pour chacun, émoticônes maison, image perso animée, conversations en onglets ou en fenêtres détachées, mode sombre, et des notes privées qui restent sur ton appareil.

## Et dans ta poche

<table>
<tr>
<td width="30%"><img src="site/img/android-liste.webp" alt="La liste de contacts sur Android"></td>
<td width="30%"><img src="site/img/android-chat.webp" alt="Une conversation sur Android"></td>
<td width="40%">Le même compte et les mêmes contacts que sur ton PC.<br><br>Ploc te prévient des nouveaux messages même quand l'appli est fermée, <b>sans aucun service Google</b> : ton téléphone ne parle qu'au serveur de Ploc.<br><br>Il faut Android 7 ou plus récent. iPhone : plus tard.</td>
</tr>
</table>

## Verrouillé par tous les bouts

Tes messages sont chiffrés sur ton appareil avec **MLS**, le standard de l'IETF ([RFC 9420](https://www.rfc-editor.org/rfc/rfc9420)). Le serveur transporte des données illisibles et les efface dès qu'elles sont livrées.

| Le serveur connaît | Il ne connaît pas |
|---|---|
| Ton identifiant, ton pseudo, ton message perso, ton image | Le contenu de tes messages |
| Ta liste de contacts | Ton mot de passe : il n'en garde qu'une empreinte |
| Qui écrit à qui, et quand | Ton email et ton numéro : jamais demandés |
| | L'historique de tes conversations |

Tu peux aussi activer la double authentification, et comparer les empreintes de sécurité avec un ami pour vérifier que personne ne s'est glissé entre vous.

> [!IMPORTANT]
> Ploc est jeune. Ne l'utilise pas pour des secrets dont ta sécurité dépend.

## Installer

| | |
|---|---|
| **[Windows, installeur](https://ploc.chat/telecharger/Ploc-setup.exe)** | Windows 10 et 11, sans droits administrateur. Se met à jour tout seul. |
| **[Windows, portable](https://ploc.chat/telecharger/Ploc-portable.exe)** | Un seul fichier, rien à installer. |
| **[Android](https://github.com/db25658/Ploc-Chat/releases/latest/download/Ploc-android.apk)** | Une APK signée. Autorise ton navigateur à installer des applis, une seule fois. |

Windows peut afficher « Windows a protégé votre ordinateur », car l'appli n'a pas encore de certificat Microsoft. Clique sur « Informations complémentaires », puis « Exécuter quand même ». Les empreintes SHA-256 sont sur [ploc.chat](https://ploc.chat/#telecharger).

## Où ça en est

| | |
|---|---|
| ✅ | Windows et Android, conversations à deux chiffrées, double authentification, contacts bloqués ou muets, mises à jour signées |
| 🚧 | Envoyer des fichiers, et ses propres émoticônes et clins d'œil |
| 💭 | iPhone, un compte sur plusieurs appareils à la fois, connexion sans envoyer le mot de passe (OPAQUE) |

## Mettre les mains dans le code

Tout est en Rust, avec une interface en HTML, CSS et JavaScript, sans framework.

| Dossier | Contenu |
|---|---|
| [`client/`](client) | L'appli Windows et Android ([Tauri](https://tauri.app)) |
| [`crypto/`](crypto) | Le chiffrement de bout en bout ([OpenMLS](https://openmls.tech)) |
| [`server/`](server) | Le serveur : comptes, contacts, relais des messages |
| [`site/`](site) | Le site ploc.chat |
| [`deploy/`](deploy) | Installer et mettre à jour son propre serveur |

Pour compiler, tester ou lire l'API : **[guide de développement](docs/DEVELOPPEMENT.md)**. Pour héberger ton propre Ploc : **[guide de déploiement](deploy/README.md)**.

Un bug, une idée ? [Ouvre un ticket](https://github.com/db25658/Ploc-Chat/issues). Si tu as trouvé une faille de sécurité, n'en publie pas les détails dans un ticket : demande d'abord un contact privé.

## Licence

Ploc est un logiciel libre sous licence **AGPL-3.0**. Il n'est affilié à aucune entreprise. Illustrations, animations et sons : créations originales du projet. Voix de la vidéo : synthèse Chatterbox, d'après la voix libre SIWIS (CC BY 4.0).
