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
    parent: site                 # chaque année appartient à un site
    fields: { year: number }
  person:
    parent: person               # table récursive (personne / enfant)
    fields: { name: string, birth: date }

views:
  sites:   { type: columns, path: [site, year] }
  family:  { type: tree, path: [person], max_depth: 20 }
  years:   { type: list, table: year, columns: [year], sort: year, desc: true }
```

Types de champs : `string`, `number`, `date` (`YYYY-MM-DD`), `datetime` (`YYYY-MM-DD HH:MM:SS`).

Chaque table reçoit une colonne `id` ; une table avec `parent` reçoit aussi
`parent_id` (clé étrangère, `ON DELETE CASCADE`). Au démarrage, les tables et
colonnes manquantes sont créées (rien n'est jamais supprimé).

### Vues

| type      | description |
|-----------|-------------|
| `list`    | tableau de toutes les lignes d'une table (`columns`, `sort`, `desc` optionnels) |
| `columns` | colonnes de navigation (style Finder) le long de `path` ; chaque table doit être enfant de la précédente. Si la dernière table est récursive, les colonnes continuent. |
| `tree`    | arbre imbriqué le long de `path`, avec récursion de la dernière table jusqu'à `max_depth` |

Chaque vue propose un formulaire de création, le parent étant pré-rempli selon
le contexte (sélection dans la colonne précédente) ou choisi dans une liste.

Pages génériques : `/t/<table>` (toutes les lignes) et `/t/<table>/<id>`
(fiche : fil d'ariane des parents, champs, enfants de chaque table fille et
création d'enfants).
