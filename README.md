# firerow

Viewer web pour une base SQLite à données hiérarchiques (site › événement,
personne › enfant, site › rôle › utilisateur…). Les applications, leurs schémas
et leurs vues sont entièrement définis dans un fichier YAML.

```bash
cargo run -- examples/demo.yaml
# → http://127.0.0.1:8080
```

Comptes de démo : `admin` / `admin` (toutes les applications) et `user` / `user`
(application « Organisation » seulement).

La démo se remplit au premier lancement avec les données de
`examples/demo.seed.yaml`. Pour repartir de zéro, supprimer `examples/demo.db`.

## Configuration

```yaml
title: Demo
database: demo.db        # relatif au fichier de config ; créé si absent
seed: demo.seed.yaml     # optionnel : données initiales
server: { host: 127.0.0.1, port: 8080 }

users:                           # comptes (optionnel : sans comptes, pas d'authentification)
  admin: { password: "$argon2id$v=19$m=19456,t=2,p=1$…" }
  user:  { password: "$argon2id$v=19$m=19456,t=2,p=1$…" }

apps:
  org:                           # une application = des tables et des vues isolées
    title: Organisation
    color: blue                  # couleur d'accent de l'application
    users: [admin, user]         # utilisateurs autorisés (défaut : tous les comptes)
    tables:
      site:
        label: Sites                 # optionnel
        display: "{name} ({city})"   # gabarit d'affichage d'une ligne (défaut : 1er champ)
        fields:
          name: { type: string, required: true, label: Nom }
          city: string               # forme courte : nom: type
      year:
        fields: { year: number }
      event:
        parent: site                 # chaque événement appartient à un site…
        fields:
          title: string
          year: { type: relation, table: year }   # …et est lié à une année
          status:                                 # liste de valeurs
            type: enum
            values:
              - { value: planned,   label: Prévu,   color: blue }
              - { value: confirmed, label: Confirmé, color: green }
          category: { type: category, values: [salon, festival] }
    views:
      sites:
        type: columns
        path: [site, event]                         # via le parent
        fields: { event: [status, year] }           # champs affichés sous chaque ligne
      years: { type: columns, path: [year, event] }   # via la relation (ou event.year)
      list:  { type: list, table: event, sort: title }

  family:
    title: Famille
    users: [admin]
    tables:
      person:
        parent:                      # table récursive (personne / enfant)
          table: person
          label: Parent              # nom du lien, vu depuis une personne
          children: Enfants          # nom de la liste, vue depuis le parent
        fields: { name: string, birth: date }
    views:
      tree: { type: tree, path: [person], max_depth: 20 }
```

### Utilisateurs et droits d'accès

La section `users` liste les comptes. Les mots de passe sont stockés sous forme
de hash **Argon2id salé** (format PHC : `$argon2id$v=19$m=…,t=…,p=…$<sel>$<hash>`),
générés avec la commande intégrée :

```bash
cargo run -- hash-password
```

Elle demande le mot de passe deux fois (sans l'afficher) et imprime le hash à
copier dans la config. Elle lit aussi une ligne sur l'entrée standard, pour un
script :

```bash
echo 'mon mot de passe' | firerow hash-password
```

Chaque appel produit un sel aléatoire différent, donc un hash différent pour un
même mot de passe.

Chaque application peut restreindre son accès avec `users: [...]` ; sans cette
clé, tous les comptes y ont accès. Un utilisateur ne voit dans le bandeau que
les applications auxquelles il a droit ; les autres répondent `403`, y compris
pour les créations.

Sans section `users`, l'authentification est désactivée (avertissement au
démarrage). Les sessions (cookie `HttpOnly`, `SameSite=Lax`, 12 h) sont gardées
en mémoire : un redémarrage du serveur déconnecte tout le monde. Le cookie n'a
pas l'attribut `Secure` : derrière un reverse proxy HTTPS, le servir en HTTPS
uniquement.

### Données initiales (`seed`)

Le fichier `seed` est chargé au démarrage dans chaque application dont toutes
les tables sont vides (il n'est donc appliqué qu'une fois). Les lignes sont
insérées dans l'ordre, avec la même validation que les formulaires :

```yaml
org:                                  # application
  site:                               # table
    - { _id: lyon, name: Lyon, city: Lyon }
  year:
    - { _id: y2026, year: 2026 }
  event:
    - { _parent: lyon, year: y2026, title: Kickoff, starts_at: 2026-03-01 09:30 }
```

`_id` donne un nom à une ligne (unique dans l'application) ; `_parent` et les
champs `relation` désignent une ligne par ce nom, qui doit être défini avant.

Pour partir d'un CSV, `examples/csv2seed.py` produit ce format (en-têtes =
champs, `--id-column` / `--parent-column` pour `_id` / `_parent`, `--rename`,
`--skip`) :

```bash
python3 examples/csv2seed.py sites.csv --app org --table site --id-column code > seed.yaml
```

### Applications

Chaque application regroupe ses propres tables et vues : une relation, un
parent ou une vue ne peut référencer que des tables de la même application.
Dans SQLite, la table `site` de l'application `org` est stockée sous le nom
`org_site` (un conflit de noms entre applications est signalé au démarrage).

`color` choisit la couleur d'accent de l'application (onglet actif, sélection,
liens, boutons, focus) : `blue`, `green`, `orange` (défaut), `purple`, `red`,
`teal`, `pink`, `yellow`, `gray` — avec une teinte adaptée au mode sombre — ou
un code `#rrggbb`. Chaque onglet d'application porte une pastille de sa couleur.

La page « Overview » d'une application présente ses chiffres clés, ses vues
(icône par type, ce qu'elles montrent) et ses tables (nombre de lignes, liens
parent / enfants / relations, champs, `ƒ` pour les champs calculés). Une
application et une vue acceptent une `description` affichée sur cette page.

### Thèmes

`theme:` (global, ou par application) choisit l'apparence :

| thème | style |
|---|---|
| `default` | sobre, sans-serif, clair ou sombre selon le système |
| `geek` | terminal : toujours sombre, monospace, coins carrés, accent néon, curseur clignotant |
| `classy` | imprimé : serif, papier ivoire, petites capitales, bordeaux (marine et or en sombre) |
| `soft` | doux : pastel, formes très arrondies, boutons en pilule |

La `color` d'une application reste prioritaire sur l'accent du thème. Les styles
sont dans `src/assets/` (`app.css`, `app.js`, `themes/*.css`) et intégrés au
binaire à la compilation ; ils sont servis sous `/assets/` avec une version
dans l'URL (cache longue durée). Un thème est un fichier CSS qui redéfinit les
variables de `app.css` (couleurs, polices, arrondis, ombres) sous
`[data-theme=nom]` ; pour en ajouter un, créer le fichier et l'ajouter à `CSS`
(`src/web.rs`) et `THEMES` (`src/config.rs`).

L'interface affiche les applications en onglets dans le bandeau du haut et,
en dessous, les vues de l'application courante.

Types de champs : `string`, `number`, `date` (`YYYY-MM-DD`), `datetime` (`YYYY-MM-DD HH:MM:SS`)
`relation` (avec `table: <cible>`), `enum` (alias `select`, `category`) et `url`.

Un champ `url` s'affiche comme un lien cliquable (ouvert dans un nouvel onglet,
sans le `https://`, raccourci s'il est long). Seules les adresses `http` et
`https` sont acceptées ; une adresse saisie sans schéma (`example.org/page`)
reçoit `https://`.

### Libellés et formats : `{lien.champ}`

Dans `display` et dans les formats `compute`, un `{...}` peut désigner un champ
de la ligne (`{title}`, `{id}`) ou d'une ligne liée : `{lien.champ}`, où le
lien est `parent`, le nom de la table parente ou un champ `relation`, et le
champ peut être `display` (le libellé de la ligne liée) :

```yaml
event:
  parent: site
  display: "{title} | {parent.display} | {year.display}"   # « Salon | Halle (Lyon) | 2026 »
  fields:
    where: { compute: "{title} @ {parent.city}" }
```

`{year}` reste la valeur brute du champ (l'id de la ligne liée). Un libellé peut
en utiliser un autre qui utilise son parent, etc. (dans une table récursive,
`"{name} < {parent.display}"` remonte la lignée, sur une profondeur bornée).
Sans `display`, le libellé est le premier champ — ou le libellé de la ligne liée
si ce premier champ est une relation. Les libellés sont calculés en SQL ; une
partie vide d'un `display` est laissée vide.

### Champs calculés (`compute`)

Un champ `string`, `url` ou `number` peut être calculé au lieu d'être saisi :

```yaml
fields:
  fullname: { type: string, compute: "{first_name} {last_name}" }
  map:      { type: url,    compute: "https://www.openstreetmap.org/search?query={name} {city}" }
  per_day:  { type: number, compute: "attendees / days", decimals: 0 }
```

- `string` / `url` : chaîne de format avec des `{champ}` (ou `{id}`). Pour une
  `url`, le format doit commencer par `http(s)://` et les valeurs (et espaces)
  sont encodées pour l'URL.
- `number` : un champ ou nombre, ou deux reliés par un opérateur (`+ - * /`) ;
  les champs utilisés doivent être des `number`. La division est décimale,
  `decimals` arrondit le résultat.
- Si une valeur utilisée est vide (ou division par zéro), le résultat est vide.
- La valeur n'est pas stockée : elle est calculée dans la requête SQL, ce qui
  permet de trier, filtrer et grouper dessus. Un champ calculé n'apparaît pas dans les formulaires et ne se remplit pas
  dans le `seed`.

### Lookups, comptages et sommes (`lookup`, `count`, `sum`)

```yaml
event:
  parent: site
  fields:
    year: { type: relation, table: year }
    city:    { lookup: parent.city }      # champ de la ligne parente
    budget:  { lookup: year.budget }      # champ de la ligne liée par `year`
site:
  fields:
    events:  { count: event }             # nombre d'enfants (ou de lignes liées)
    total:   { sum: event.attendees }     # somme d'un champ number sur ces lignes
year:
  fields:
    events:  { count: event }             # ici via la relation `year` des events
```

- `lookup: <lien>.<champ>` reprend un champ de la ligne liée par `parent`
  (ou le nom de la table parente : `site.city`) ou par un champ `relation` ; il prend le type du champ visé (badge d'un enum,
  lien d'une url…), `type` est donc inutile.
- `count: <table>` compte les lignes liées, résolu comme une étape de `path`
  (`count: event.year` s'il y a plusieurs relations).
- `sum: <table>.<champ>` additionne un champ `number` (stocké) des lignes
  liées, résolues comme pour `count` (`sum: event.year.attendees` pour
  préciser la relation) ; 0 sans ligne liée, `decimals` arrondit.
- Les champs calculés peuvent s'utiliser entre eux : `lookup` d'un champ
  calculé (`lookup: parent.parent_name` où `parent_name` est lui-même un
  lookup, soit le grand-parent), `sum` d'un `compute`, formule utilisant une
  autre formule… Les boucles sont refusées au démarrage (avec le chemin, ex.
  `event.a → site.b → event.a`) et une chaîne compte au plus 5 champs calculés.
- Comme les champs calculés : non stockés, calculés en SQL (triables,
  filtrables, groupables), absents des formulaires. Une formule ou un format
  `compute` peut les utiliser (`compute: "attendees / capacity"` avec
  `capacity: { lookup: parent.capacity }`).

### Champs à valeurs (`enum`)

Un champ `enum` prend une valeur parmi `values`. Chaque valeur s'écrit soit
`draft`, soit `{ value: draft, label: Brouillon, color: gray }`. Les couleurs
possibles sont `blue`, `green`, `orange`, `purple`, `red`, `teal`, `pink`,
`yellow`, `gray` ou un code `#rrggbb` ; sans couleur, elles sont attribuées
automatiquement. La saisie se fait par liste déroulante, la valeur est stockée
en texte (`value`), validée, et affichée comme un badge coloré (`label`).

### Noms des liens parent / enfants

`parent` s'écrit `parent: site` ou, pour nommer le lien dans les deux sens :

```yaml
parent: { table: person, label: Parent, children: Enfants }
```

`label` nomme le parent vu depuis une ligne (champ de la fiche, colonne de
table, formulaire) ; `children` nomme la liste des lignes sous un parent (table
de la fiche, titre de colonne, arbre). Par défaut, ce sont les libellés des
tables.

### Relations

Un champ `relation` est une clé étrangère vers une ligne d'une autre table (ou
de la même). Il est stocké en `INTEGER REFERENCES cible(id) ON DELETE SET NULL`,
saisi via une liste déroulante, et affiché comme un lien vers la ligne cible.
Contrairement à `parent` (un seul par table, définit la hiérarchie), une table
peut avoir autant de relations que voulu. `reverse` nomme la liste des lignes
qui pointent vers une fiche via cette relation (par défaut « Events via year ») :

```yaml
year: { type: relation, table: year, reverse: Événements de l'année }
```

La fiche d'une ligne affiche toutes les lignes qui y sont liées : ses enfants
(via `parent`) et les lignes des autres tables qui la référencent (via chaque
champ relation), avec un formulaire de création pré-rempli.

Chaque table reçoit une colonne `id` ; une table avec `parent` reçoit aussi
`parent_id` (clé étrangère, `ON DELETE CASCADE`). Au démarrage, les tables et
colonnes manquantes sont créées (rien n'est jamais supprimé).

### Vues

| type      | description |
|-----------|-------------|
| `list`    | tableau de toutes les lignes d'une table (`columns`, `sort`, `desc` optionnels) |
| `columns` | colonnes de navigation (style Finder) le long de `path`. Si la dernière table est récursive, les colonnes continuent. |
| `split`   | liste de toutes les lignes d'une `table` à gauche (`fields` optionnels sous chaque ligne, filtre, bouton Create) et fiche complète de la ligne sélectionnée à droite (alias : `details`) |
| `tree`    | arbre imbriqué le long de `path`, avec récursion de la dernière table jusqu'à `max_depth` |

### Filtrer, trier, grouper (`list` et `split`)

```yaml
events:
  type: list
  table: event
  filter:                          # conditions combinées (ET)
    status: { not: cancelled }     # valeur, [valeurs], null, ou { not: ... }
    category: [fair, festival]
  sort: starts_at                  # tri initial (desc: true pour décroissant)
  desc: true
  group: year                      # onglets par valeur du champ
```

- `filter` restreint les lignes affichées (en SQL). Pour un champ `relation`,
  la valeur est l'`id` de la ligne cible. `{ not: x }` garde aussi les lignes
  sans valeur.
- `count(<table>)` filtre sur le nombre de lignes liées, résolu comme une
  étape de `path` (enfants via `parent`, ou relation ; `count(event.year)` si
  plusieurs relations) : `count(person): 0` (personnes sans enfant),
  `count(event): { not: 0 }` (sites qui ont au moins un événement).
- `sort` / `desc` fixent l'ordre ; dans une table, un clic sur un en-tête
  re-trie ensuite.
- `group` ajoute une barre d'onglets « All » + une par valeur, avec le nombre
  de lignes (badges colorés pour un `enum`, dans l'ordre de ses `values` ;
  numérique ou alphabétique sinon ; « None » en dernier). Au-delà de 7
  valeurs, les onglets deviennent une liste déroulante. Le groupe choisi est
  dans l'URL (`?g=…`).

Pour `columns` et `tree`, `fields: { <table>: [champs…] }` choisit les champs
affichés sous (ou à côté de) chaque ligne. Dans la vue colonnes, cliquer sur une ligne affiche ses enfants dans la colonne
suivante ; dans la dernière colonne, cela ouvre directement sa fiche dans la
modale. La flèche ↗ de chaque ligne (au survol) ouvre sa fiche, quelle que soit
la colonne. Les colonnes affichent aussi le nombre d'éléments
enfants de chaque ligne et un champ de filtre.

Chaque étape de `path` est liée à la précédente soit par `parent`, soit par
un champ relation : `table` (lien détecté automatiquement s'il est unique)
ou `table.champ` (relation explicite).

Chaque vue propose un bouton « Create » (couleur de l'application) qui ouvre le
formulaire de création dans une fenêtre modale, le parent étant pré-rempli selon
le contexte (sélection dans la colonne précédente) ou choisi dans une liste.

Dans une vue `list`, `columns` liste les champs affichés ; la colonne du
libellé (`display`) et celle du parent viennent alors en tête. Pour les placer
ou les masquer, nommez-les dans la liste avec les mots-clés `display` et
`parent` : seules les colonnes listées s'affichent, dans l'ordre (un vrai
champ nommé `display` ou `parent` l'emporte sur le mot-clé).

```yaml
columns: [display, status, parent, year]   # libellé, statut, parent, année
columns: [title, status]                    # libellé et parent en tête, puis title, status
```

Les tables (vues `list`, pages `/t/<table>` et enfants d'une fiche) sont
affichées dans des cartes : colonnes triables d'un clic sur l'en-tête, filtre,
ligne entière cliquable vers la fiche, bouton « Create »
dans l'en-tête de la carte. La première colonne est le libellé de la ligne (`display`).

La fiche d'une ligne affiche ses champs en grille libellé / valeur, puis une
table par lien entrant : les enfants (`parent`) et les lignes qui la
référencent via un champ `relation`.

### Modifier, supprimer, lier

Ces actions se font depuis la fiche d'une ligne (page, modale ou panneau d'une
vue `split`) :

- **Edit** ouvre le formulaire pré-rempli, parent compris (impossible de placer
  une ligne d'une table récursive sous elle-même ou sous un descendant).
- **Delete** demande confirmation en annonçant les conséquences : les enfants
  (via `parent`, récursivement) sont supprimés avec la ligne ; les lignes qui
  la référencent via une `relation` sont gardées, sans ce lien. Le tout dans
  une transaction.
- Dans les tables de la fiche, **Link** rattache une ligne existante (champ
  `relation`, ou parent d'une table récursive) et **×** (au survol) défait le
  lien quand il est facultatif : relation non obligatoire, ou parent d'une
  table récursive (la ligne devient une racine). Un enfant d'une table non
  récursive ne se délie pas : il se supprime ou change de parent via Edit.

Dans les vues, la fiche s'ouvre dans une fenêtre modale (clic sur une ligne de
table, un lien vers une ligne, un nœud d'arbre, la flèche ↗ ou la dernière
colonne d'une vue colonnes). Les liens de la modale y restent ; l'URL de la page garde
`?open=<fiche>`, si bien qu'un rechargement ou une création faite depuis la
modale la rouvre. « Full page » ouvre la fiche en pleine page ; sans
JavaScript, les liens mènent directement à la page de la fiche.

URL : `/a/<app>` (aperçu des vues et tables), `/a/<app>/v/<vue>`, et les pages
génériques `/a/<app>/t/<table>` (toutes les lignes) et `/a/<app>/t/<table>/<id>`
(fiche : fil d'ariane des parents, champs, enfants de chaque table fille et
création d'enfants).
