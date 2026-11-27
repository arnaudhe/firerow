# firerow

Viewer web pour une base SQLite à données hiérarchiques (site › année › événement,
personne › enfant, site › rôle › utilisateur…). Le schéma et les vues sont
entièrement définis dans un fichier YAML.

```bash
cargo run -- examples/demo.yaml
# → http://127.0.0.1:8080
```

## Configuration

```yaml
title: Demo
database: demo.db        # relatif au fichier de config ; créé si absent
server: { host: 127.0.0.1, port: 8080 }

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
  person:
    parent: person               # table récursive (personne / enfant)
    fields: { name: string, birth: date }

views:
  sites:   { type: columns, path: [site, event] }       # via le parent
  years:   { type: columns, path: [year, event] }       # via la relation (ou event.year)
  family:  { type: tree, path: [person], max_depth: 20 }
  years:   { type: list, table: year, columns: [year], sort: year, desc: true }
```

Types de champs : `string`, `number`, `date` (`YYYY-MM-DD`), `datetime` (`YYYY-MM-DD HH:MM:SS`)
et `relation` (avec `table: <cible>`).

### Relations

Un champ `relation` est une clé étrangère vers une ligne d'une autre table (ou
de la même). Il est stocké en `INTEGER REFERENCES cible(id) ON DELETE SET NULL`,
saisi via une liste déroulante, et affiché comme un lien vers la ligne cible.
Contrairement à `parent` (un seul par table, définit la hiérarchie), une table
peut avoir autant de relations que voulu.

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
| `tree`    | arbre imbriqué le long de `path`, avec récursion de la dernière table jusqu'à `max_depth` |

Chaque étape de `path` est liée à la précédente soit par `parent`, soit par
un champ relation : `table` (lien détecté automatiquement s'il est unique)
ou `table.champ` (relation explicite).

Chaque vue propose un formulaire de création, le parent étant pré-rempli selon
le contexte (sélection dans la colonne précédente) ou choisi dans une liste.

Pages génériques : `/t/<table>` (toutes les lignes) et `/t/<table>/<id>`
(fiche : fil d'ariane des parents, champs, enfants de chaque table fille et
création d'enfants).
