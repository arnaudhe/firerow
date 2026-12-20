//! End-to-end tests of the examples (`examples/<name>/<name>.yaml`, mostly
//! `events`): every page, form action, access right, security check and API
//! route, through the real router, in memory (no server, no port). Each test
//! runs on its own copy of an example's database, so tests are independent
//! and run in parallel.

use std::path::Path;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

/// Token of the examples' API-only user `bot` (write on `events`, read on `family`).
const BOT: &str = "frw_6abbcf1b20a9c9ddbf55a0b1ade3f6c507d67dff21d3d5f33dc5f50308997355";

/// A fresh copy of an example.
struct Demo {
    _dir: tempfile::TempDir,
    router: Router,
}

/// A response: status, redirect target and body.
struct Res {
    status: StatusCode,
    location: Option<String>,
    cookie: Option<String>,
    body: String,
}

impl Res {
    fn json(&self) -> Value {
        serde_json::from_str(&self.body).unwrap_or_else(|e| panic!("not JSON ({e}): {}", self.body))
    }
    fn location(&self) -> &str {
        self.location.as_deref().unwrap_or_else(|| panic!("no redirect (status {})", self.status))
    }
}

impl Demo {
    /// The `events` example.
    fn new() -> Self {
        Demo::example("events")
    }

    /// The example `name`: `examples/<name>/<name>.yaml` and its seed.
    fn example(name: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let example = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples").join(name);
        for f in [format!("{name}.yaml"), format!("{name}.seed.yaml")] {
            std::fs::copy(example.join(&f), dir.path().join(&f)).unwrap();
        }
        let (_, router) = firerow::open(&dir.path().join(format!("{name}.yaml"))).unwrap();
        Demo { _dir: dir, router }
    }

    /// An app of its own: `config` and `seed` YAML (the examples' users).
    fn with(config: &str, seed: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let demo =
            std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/events/events.yaml")).unwrap();
        let users = &demo[demo.find("\nusers:").unwrap()..demo.find("\napps:").unwrap()];
        let yaml = format!("database: app.db\nseed: seed.yaml\n{users}\n{config}");
        std::fs::write(dir.path().join("app.yaml"), yaml).unwrap();
        std::fs::write(dir.path().join("seed.yaml"), seed).unwrap();
        let (_, router) = firerow::open(&dir.path().join("app.yaml")).unwrap();
        Demo { _dir: dir, router }
    }

    async fn send(&self, req: Request<Body>) -> Res {
        let res = self.router.clone().oneshot(req).await.unwrap();
        let header = |h| res.headers().get(h).and_then(|v| v.to_str().ok()).map(String::from);
        let (status, location, cookie) = (res.status(), header(header::LOCATION), header(header::SET_COOKIE));
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        Res { status, location, cookie, body: String::from_utf8_lossy(&bytes).into_owned() }
    }

    /// Logs in and returns the session cookie.
    async fn login(&self, user: &str) -> String {
        let res = self.form("/login", None, &[("username", user), ("password", user)]).await;
        assert_eq!(res.status, StatusCode::SEE_OTHER, "login {user}");
        res.cookie.expect("session cookie").split(';').next().unwrap().to_string()
    }

    async fn get(&self, path: &str, cookie: Option<&str>) -> Res {
        let mut req = Request::get(path);
        if let Some(c) = cookie {
            req = req.header(header::COOKIE, c);
        }
        self.send(req.body(Body::empty()).unwrap()).await
    }

    async fn form(&self, path: &str, cookie: Option<&str>, fields: &[(&str, &str)]) -> Res {
        self.form_with(path, cookie, fields, None).await
    }

    async fn form_with(&self, path: &str, cookie: Option<&str>, fields: &[(&str, &str)], origin: Option<&str>) -> Res {
        let body: String =
            fields.iter().map(|(k, v)| format!("{}={}", urlencode(k), urlencode(v))).collect::<Vec<_>>().join("&");
        let mut req = Request::post(path).header(header::CONTENT_TYPE, "application/x-www-form-urlencoded");
        if let Some(c) = cookie {
            req = req.header(header::COOKIE, c);
        }
        if let Some(o) = origin {
            req = req.header(header::ORIGIN, o);
        }
        self.send(req.body(Body::from(body)).unwrap()).await
    }

    /// An API call with the `bot` token (`token: None` for no token).
    async fn api(&self, method: &str, path: &str, body: Option<Value>, token: Option<&str>) -> Res {
        let mut req = Request::builder().method(method).uri(path);
        if let Some(t) = token {
            req = req.header(header::AUTHORIZATION, format!("Bearer {t}"));
        }
        let body = match body {
            Some(b) => {
                req = req.header(header::CONTENT_TYPE, "application/json");
                Body::from(b.to_string())
            }
            None => Body::empty(),
        };
        self.send(req.body(body).unwrap()).await
    }

    /// A row through the API, `None` when it does not exist.
    async fn row(&self, app: &str, table: &str, id: i64) -> Option<Value> {
        let res = self.api("GET", &format!("/api/{app}/{table}/{id}"), None, Some(BOT)).await;
        (res.status == StatusCode::OK).then(|| res.json())
    }
}

fn urlencode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

#[tokio::test]
async fn every_page_answers() {
    let demo = Demo::new();
    let admin = demo.login("admin").await;
    // With a single app, the home page leads to it.
    assert_eq!(demo.get("/", Some(&admin)).await.location(), "/a/events");
    for path in [
        "/a/events",
        "/a/events/v/sites",
        "/a/events/v/sites?sel=1",
        "/a/events/v/sites?sel=1,1",
        "/a/events/v/years?sel=2",
        "/a/events/v/sites_tree",
        "/a/events/v/staff?sel=1,2",
        "/a/events/v/venues",
        "/a/events/v/venues?sel=2&g=x",
        "/a/events/v/members?g=limited",
        "/a/events/v/pipeline",
        "/a/events/v/events?g=planned",
        "/a/events/v/active",
        "/a/events/v/upcoming",
        "/a/events/t/site",
        "/a/events/t/event/1",
        "/a/events/t/site/1?partial=1&back=/a/events/v/sites",
        "/assets/app.css",
        "/assets/app.js",
        "/assets/icon.svg",
    ] {
        assert_eq!(demo.get(path, Some(&admin)).await.status, StatusCode::OK, "GET {path}");
    }
    assert_eq!(demo.get("/a/events/t/nope", Some(&admin)).await.status, StatusCode::NOT_FOUND);
    assert_eq!(demo.get("/a/events/t/site/999", Some(&admin)).await.status, StatusCode::NOT_FOUND);
    assert_eq!(demo.get("/a/nope", Some(&admin)).await.status, StatusCode::NOT_FOUND);
}

/// A field's `display` and `decimals` change what pages show, not the value.
#[tokio::test]
async fn fields_are_displayed_with_their_format() {
    let erp = Demo::example("erp");
    let admin = erp.login("admin").await;
    let page = erp.get("/a/erp/v/boards?sel=1", Some(&admin)).await.body;
    assert!(page.contains("5.78 €") && page.contains("2.40 €"), "price and bare price: decimals, then the display");
    assert!(page.contains(r#"data-sort="1.85""#), "tables sort on the value");
    // Everything else uses the value.
    let pcb = erp.api("GET", "/api/erp/pcb/1", None, None).await;
    assert_eq!(pcb.status, StatusCode::UNAUTHORIZED);
    let req = Request::get("/api/erp/pcb/1").header(header::COOKIE, &admin).body(Body::empty()).unwrap();
    let pcb: Value = serde_json::from_str(&erp.send(req).await.body).unwrap();
    assert_eq!((pcb["fields"]["bare_price"].clone(), pcb["fields"]["price"].clone()), (json!(2.4), json!(5.78)));
    let form = &page[page.find("Edit record").unwrap()..];
    assert!(form.contains(r#"value="2.4""#), "forms edit the value");

    // Links show their `text`, or the shortened link.
    let events = Demo::new();
    let admin = events.login("admin").await;
    let page = events.get("/a/events/t/site", Some(&admin)).await.body;
    assert!(page.contains(r#"title="https://www.paris-expo.example/salons/2026">www.paris-expo.example ↗"#), "{page}");
    assert!(page.contains(">Map of Lyon ↗<"), "a computed link with its text");
    let edit = events.get("/a/events/t/site/2", Some(&admin)).await.body;
    let form = &edit[edit.find("Edit record").unwrap()..];
    assert!(form.contains(r#"value="https://www.paris-expo.example/salons/2026""#), "forms edit the link");
}

/// Every example loads, fills itself from its seed, and every page of each of
/// its apps (overview, views, tables) answers.
#[tokio::test]
async fn every_example_answers() {
    for name in ["events", "family", "erp", "tracker"] {
        let demo = Demo::example(name);
        let admin = demo.login("admin").await;
        // The home page lists the apps, or leads to the only one.
        let home = demo.get("/", Some(&admin)).await;
        let links: Vec<String> = match &home.location {
            Some(app) => vec![app.clone()],
            None => home
                .body
                .split("href=\"")
                .skip(1)
                .filter_map(|h| h.split('"').next())
                .filter(|h| h.starts_with("/a/"))
                .map(String::from)
                .collect(),
        };
        assert!(!links.is_empty(), "{name}: no apps on the home page");
        for app in links {
            let overview = demo.get(&app, Some(&admin)).await;
            assert_eq!(overview.status, StatusCode::OK, "{name}: GET {app}");
            let pages: Vec<String> = overview
                .body
                .split("href=\"")
                .skip(1)
                .filter_map(|h| h.split('"').next())
                .filter(|h| h.starts_with(&format!("{app}/")))
                .map(String::from)
                .collect();
            assert!(pages.len() > 2, "{name}: no views or tables on {app}");
            for page in pages {
                assert_eq!(demo.get(&page, Some(&admin)).await.status, StatusCode::OK, "{name}: GET {page}");
            }
        }
    }
}

#[tokio::test]
async fn pages_show_the_data() {
    let demo = Demo::new();
    let admin = demo.login("admin").await;
    let page = demo.get("/a/events/v/events?g=planned", Some(&admin)).await.body;
    assert!(page.contains("Nuits sonores") && !page.contains("Agriculture Show"), "group filter");
    // Labels using linked rows, computed fields, lookups.
    let user = demo.get("/a/events/t/user/1", Some(&admin)).await.body;
    assert!(user.contains("Administrator · Halle Tony Garnier"), "display with {{site.name}}");
    let family = Demo::example("family");
    let family_admin = family.login("admin").await;
    let person = family.get("/a/family/t/person/6", Some(&family_admin)).await.body;
    assert!(person.contains("Pierre Dupont") && person.contains("Jean Dupont"), "chained lookups");
    // Expressions: a filter with {now}, a computed age from today.
    let upcoming = demo.get("/a/events/v/upcoming", Some(&admin)).await.body;
    assert!(upcoming.contains("2027-04-28") && !upcoming.contains("Bike Show"), "future events only");
    assert!(!upcoming.contains("River Festival"), "cancelled events left out");
    let jean = family.row("family", "person", 1).await.unwrap();
    assert!(jean["fields"]["age"].as_f64().unwrap() >= 94.0, "{jean}");
}

#[tokio::test]
async fn access_rights() {
    let demo = Demo::new();
    let anonymous = demo.get("/a/events/v/events", None).await;
    assert_eq!(anonymous.status, StatusCode::SEE_OTHER);
    assert!(anonymous.location().starts_with("/login?next="));
    assert_eq!(
        demo.form("/login", None, &[("username", "admin"), ("password", "nope")]).await.status,
        StatusCode::UNAUTHORIZED
    );

    let user = demo.login("user").await; // read-only on events (and nothing on family)
    let family = Demo::example("family");
    let family_user = family.login("user").await;
    assert_eq!(family.get("/a/family", Some(&family_user)).await.status, StatusCode::FORBIDDEN);
    // The app name is checked as the router reads it: percent-encoded too.
    for path in ["/a/%66amily", "/a/%66%61mily/t/person", "/a/f%61mily/v/people"] {
        assert_eq!(family.get(path, Some(&family_user)).await.status, StatusCode::FORBIDDEN, "{path}");
    }
    let events = demo.get("/a/events/v/events", Some(&user)).await;
    assert_eq!(events.status, StatusCode::OK);
    assert!(events.body.contains("Read only") && !events.body.contains("create-btn"), "no Create button");
    let write = demo.form("/a/events/create/site", Some(&user), &[("name", "X")]).await;
    assert_eq!(write.status, StatusCode::FORBIDDEN);
    let write = demo.form("/a/%65vents/create/site", Some(&user), &[("name", "X")]).await;
    assert_eq!(write.status, StatusCode::FORBIDDEN);
    let write = demo.form("/a/%65vents/delete/site/1", Some(&user), &[]).await;
    assert_eq!(write.status, StatusCode::FORBIDDEN);
    let admin = demo.login("admin").await;
    assert!(demo.get("/a/events/v/events", Some(&admin)).await.body.contains("create-btn"));
}

#[tokio::test]
async fn security_checks() {
    let demo = Demo::new();
    let admin = demo.login("admin").await;
    // Cross-site form posts are refused (with or without a session).
    let cross =
        demo.form_with("/a/events/create/site", Some(&admin), &[("name", "X")], Some("http://evil.example")).await;
    assert_eq!(cross.status, StatusCode::FORBIDDEN);
    let same = demo.form_with("/a/events/create/site", Some(&admin), &[("name", "X")], Some("http://localhost")).await;
    assert_eq!(same.status, StatusCode::FORBIDDEN, "no Host header here: origin does not match");
    // Redirect targets stay on the site.
    let res = demo.form("/a/events/create/site", Some(&admin), &[("name", "Y"), ("_return", "/\\evil.example")]).await;
    assert_eq!(res.location(), "/a/events/t/site");
    let res =
        demo.form("/login", None, &[("username", "admin"), ("password", "admin"), ("next", "//evil.example")]).await;
    assert_eq!(res.location(), "/");
}

#[tokio::test]
async fn create_edit_delete() {
    let demo = Demo::new();
    let admin = demo.login("admin").await;
    let res = demo
        .form(
            "/a/events/create/site",
            Some(&admin),
            &[("name", "Zénith"), ("city", "Nantes"), ("_return", "/a/events/t/site")],
        )
        .await;
    assert_eq!(res.location(), "/a/events/t/site");
    let site = demo.row("events", "site", 4).await.expect("created");
    assert_eq!(site["fields"]["name"], "Zénith");

    // Invalid values come back as an error, nothing is written.
    let res = demo
        .form(
            "/a/events/create/event",
            Some(&admin),
            &[("_parent", "4"), ("title", "T"), ("year", "1"), ("status", "bogus")],
        )
        .await;
    assert!(res.location().contains("error="), "{}", res.location());
    assert!(demo.row("events", "event", 12).await.is_none());
    // A key already taken (sites are found by their name).
    let res = demo.form("/a/events/create/site", Some(&admin), &[("name", "Hangar 14"), ("city", "X")]).await;
    assert!(res.location().contains("another%20row%20of%20Sites%20already%20has%20this%20value"), "{}", res.location());

    let res = demo.form("/a/events/update/site/4", Some(&admin), &[("name", "Le Zénith"), ("city", "Nantes")]).await;
    assert!(!res.location().contains("error="));
    assert_eq!(demo.row("events", "site", 4).await.unwrap()["fields"]["name"], "Le Zénith");

    // Deleting a site deletes its events (and roles, users), keeps the years.
    let res = demo.form("/a/events/delete/site/2", Some(&admin), &[("_return", "/a/events/t/site")]).await;
    assert_eq!(res.location(), "/a/events/t/site");
    assert!(demo.row("events", "site", 2).await.is_none());
    assert!(demo.row("events", "event", 5).await.is_none(), "cascade");
    assert!(demo.row("events", "year", 1).await.is_some());
}

#[tokio::test]
async fn links_and_cycles() {
    let family = Demo::example("family");
    let admin = family.login("admin").await;
    // Jean (1) cannot become a child of his great-grandchild Emma (10).
    let res = family.form("/a/family/update/person/1", Some(&admin), &[("_parent", "10"), ("name", "Jean")]).await;
    assert!(res.location().contains("error="));
    // Link Léa (8) under Marthe (2), then unlink her: she becomes a root.
    family.form("/a/family/link/person", Some(&admin), &[("_row", "8"), ("_col", "parent_id"), ("_to", "2")]).await;
    assert_eq!(family.row("family", "person", 8).await.unwrap()["fields"]["parent"], 2);
    family.form("/a/family/unlink/person/8", Some(&admin), &[("_col", "parent_id")]).await;
    assert_eq!(family.row("family", "person", 8).await.unwrap()["fields"]["parent"], Value::Null);
    // A required link cannot be unlinked.
    let demo = Demo::new();
    let admin = demo.login("admin").await;
    let res = demo.form("/a/events/unlink/event/1", Some(&admin), &[("_col", "year")]).await;
    assert!(res.location().contains("error="));
}

#[tokio::test]
async fn board_moves() {
    let demo = Demo::new();
    let admin = demo.login("admin").await;
    let res = demo.form("/a/events/set/event/4", Some(&admin), &[("_field", "status"), ("_value", "cancelled")]).await;
    assert_eq!(res.status, StatusCode::NO_CONTENT);
    assert_eq!(demo.row("events", "event", 4).await.unwrap()["fields"]["status"], "cancelled");
    let res = demo.form("/a/events/set/event/4", Some(&admin), &[("_field", "status"), ("_value", "bogus")]).await;
    assert_eq!(res.status, StatusCode::BAD_REQUEST);
    let user = demo.login("user").await;
    let res = demo.form("/a/events/set/event/4", Some(&user), &[("_field", "status"), ("_value", "planned")]).await;
    assert_eq!(res.status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn api_authentication() {
    let demo = Demo::new();
    assert_eq!(demo.api("GET", "/api", None, None).await.status, StatusCode::UNAUTHORIZED);
    let bad = demo.api("GET", "/api", None, Some("frw_nope")).await;
    assert_eq!(bad.status, StatusCode::UNAUTHORIZED);
    assert!(bad.json()["error"].as_str().unwrap().contains("invalid token"));
    let apps = demo.api("GET", "/api", None, Some(BOT)).await.json();
    assert_eq!(
        apps["apps"],
        json!([
            { "name": "events", "title": "Events", "access": "write" },
        ])
    );
    // A logged-in browser can use its session; cross-site changes are refused.
    let user = demo.login("user").await;
    let req = Request::get("/api/events/site").header(header::COOKIE, &user).body(Body::empty()).unwrap();
    assert_eq!(demo.send(req).await.status, StatusCode::OK);
    let req = Request::delete("/api/events/site/1")
        .header(header::COOKIE, &user)
        .header(header::ORIGIN, "http://evil.example")
        .body(Body::empty())
        .unwrap();
    assert_eq!(demo.send(req).await.status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn api_reads() {
    let demo = Demo::new();
    let schema = demo.api("GET", "/api/events", None, Some(BOT)).await.json();
    let status = &schema["tables"]["event"]["fields"]["status"];
    assert_eq!(status["type"], "enum");
    assert_eq!(status["values"][0]["value"], "planned");
    assert_eq!(schema["tables"]["event"]["fields"]["per_day"]["computed"], true);

    let list = demo.api("GET", "/api/events/event?status=planned&sort=starts_at&limit=2", None, Some(BOT)).await.json();
    assert_eq!(list["total"], 3);
    assert_eq!(list["rows"].as_array().unwrap().len(), 2);
    assert_eq!(list["rows"][0]["label"], "Nuits sonores");
    let page2 =
        demo.api("GET", "/api/events/event?status=planned&sort=starts_at&limit=2&offset=2", None, Some(BOT)).await;
    assert_eq!(page2.json()["rows"].as_array().unwrap().len(), 1);
    let children = demo.api("GET", "/api/events/event?site=1", None, Some(BOT)).await.json();
    assert_eq!(children["total"], 4);
    let leaves = Demo::example("family").api("GET", "/api/family/person?kids=0", None, Some(BOT)).await.json();
    assert_eq!(leaves["total"], 5, "filter on a count field");

    let event = demo.api("GET", "/api/events/event/4", None, Some(BOT)).await.json();
    assert_eq!(event["fields"]["site"], 1, "the owner link, as an id");
    assert_eq!(event["fields"]["city"], "Lyon", "lookup");
    assert_eq!(event["fields"]["year"], 2, "relation as id");

    for (path, want) in [
        ("/api/events/nope", 404),
        ("/api/events/event/999", 404),
        ("/api/events/event?nope=1", 400),
        ("/api/events/event?sort=nope", 400),
    ] {
        assert_eq!(demo.api("GET", path, None, Some(BOT)).await.status.as_u16(), want, "{path}");
    }
}

#[tokio::test]
async fn api_writes() {
    let demo = Demo::new();
    let new_event =
        json!({ "fields": { "site": 1, "title": "API", "year": 2, "status": "planned", "attendees": 120, "days": 2 } });
    let created = demo.api("POST", "/api/events/event", Some(new_event), Some(BOT)).await;
    assert_eq!(created.status, StatusCode::CREATED);
    let created = created.json();
    assert_eq!(created["fields"]["per_day"], 60.0, "computed on read");
    let id = created["id"].as_i64().unwrap();

    let patched = demo
        .api("PATCH", &format!("/api/events/event/{id}"), Some(json!({ "fields": { "days": 4 } })), Some(BOT))
        .await;
    assert_eq!(patched.json()["fields"]["per_day"], 30.0);
    assert_eq!(patched.json()["fields"]["title"], "API", "other fields kept");

    for (body, msg) in [
        (json!({ "fields": { "site": 1, "title": "x", "year": 2, "status": "bogus" } }), "not one of"),
        (json!({ "fields": { "site": 1, "title": "x", "per_day": 3 } }), "computed"),
        (json!({ "fields": { "nope": 1 } }), "unknown field"),
        (json!({ "nope": 1 }), "invalid JSON body"),
        // The key of events is (site, year, title).
        (json!({ "fields": { "site": 1, "title": "Bike Show", "year": 1 } }), "another row of Events already has"),
    ] {
        let res = demo.api("POST", "/api/events/event", Some(body), Some(BOT)).await;
        assert_eq!(res.status, StatusCode::BAD_REQUEST);
        assert!(res.json()["error"].as_str().unwrap().contains(msg), "{}", res.body);
    }
    let family = Demo::example("family");
    let read_only =
        family.api("POST", "/api/family/person", Some(json!({ "fields": { "name": "X" } })), Some(BOT)).await;
    assert_eq!(read_only.status, StatusCode::FORBIDDEN);

    let deleted = demo.api("DELETE", "/api/events/site/3", None, Some(BOT)).await.json();
    assert_eq!(deleted["deleted"], json!({ "site": 1, "event": 3, "role": 1, "user": 1 }));
    assert!(demo.row("events", "event", 9).await.is_none());
}

/// `{me}` is the row of the logged-in user: the same view shows each user
/// their own rows, request after request.
#[tokio::test]
async fn me_is_the_logged_in_user() {
    let demo = Demo::with(
        r#"
apps:
  work:
    me: member.login
    tables:
      member: { fields: { name: string, login: string } }
      task:
        links:
          owner: { to: member, reverse: tasks, default: "{me}" }
        fields:
          title: string
          due: { type: date, default: { add: [today, 7] } }
          state: { type: enum, values: [todo, done], default: todo }
          late: { when: { due: { lt: "{today}" } } }
    views:
      mine: { type: list, table: task, filter: { owner: "{me}" } }
      late: { type: list, table: task, filter: { late: true } }
"#,
        r#"
work:
  member:
    - { _id: a, name: Ann, login: admin }
    - { _id: u, name: Ugo, login: user }
  task:
    - { title: Admin task, owner: a, due: 2000-01-01 }
    - { title: User task, owner: u, due: 2999-01-01 }
"#,
    );
    let (admin, user) = (demo.login("admin").await, demo.login("user").await);
    for _ in 0..2 {
        let page = demo.get("/a/work/v/mine", Some(&admin)).await.body;
        assert!(page.contains("Admin task") && !page.contains("User task"), "admin sees their task only");
        let page = demo.get("/a/work/v/mine", Some(&user)).await.body;
        assert!(page.contains("User task") && !page.contains("Admin task"), "user sees their task only");
    }
    let page = demo.get("/a/work/v/late", Some(&user)).await.body;
    assert!(page.contains("Admin task") && !page.contains("User task"), "{{today}}");
    // A new task starts with the defaults: the user, in a week, to do.
    let in_a_week = (chrono::Local::now().date_naive() + chrono::Duration::days(7)).format("%Y-%m-%d").to_string();
    let page = demo.get("/a/work/v/mine", Some(&user)).await.body;
    let form = &page[page.find("New record").expect("a create form")..];
    assert!(form.contains(&format!(r#"value="{in_a_week}""#)), "due prefilled");
    assert!(form.contains(r#"<option value="2" selected>Ugo</option>"#), "owner prefilled with {{me}}");
    assert!(form.contains(r#"<option value="todo" selected>"#), "state prefilled");
    let created = demo.api("POST", "/api/work/task", Some(json!({ "fields": { "title": "By API" } })), Some(BOT)).await;
    let created = created.json();
    assert_eq!(
        (created["fields"]["due"].as_str(), created["fields"]["state"].as_str()),
        (Some(in_a_week.as_str()), Some("todo"))
    );
    assert_eq!(created["fields"]["owner"], Value::Null, "bot has no member row");
    // The API filters on computed fields too.
    let rows = demo.api("GET", "/api/work/task?late=true", None, Some(BOT)).await.json();
    assert_eq!(rows["total"], 1);
    assert_eq!(rows["rows"][0]["fields"]["late"], true);
}

/// A stored bool: a No / Yes drop-down (No by default), and a checklist
/// view that ticks it in place.
#[tokio::test]
async fn checklists_tick_bools() {
    let demo = Demo::with(
        r#"
apps:
  todo:
    users: { admin: write, user: read, bot: read }
    tables:
      task:
        fields:
          title: string
          done: { type: bool, label: Done }
          urgent: { type: bool, default: true }
    views:
      list: { type: checklist, table: task, field: done, fields: [urgent] }
      open: { type: checklist, table: task, field: done, filter: { done: false } }
"#,
        "todo:\n  task:\n    - { title: Buy milk }\n    - { title: Call Ann, done: true }\n",
    );
    let (admin, user) = (demo.login("admin").await, demo.login("user").await);
    let page = demo.get("/a/todo/v/list", Some(&admin)).await.body;
    assert!(page.contains(r#"<li class="check-item" data-id="1">"#), "{page}");
    assert!(page.contains(r#"<li class="check-item done" data-id="2"><input type="checkbox" checked"#));
    assert!(page.contains(r#"<span class="check-done">1</span> / 2"#));
    // The create form: No / Yes, with the defaults selected.
    let form = &page[page.find("New record").unwrap()..];
    assert!(
        form.contains(r#"<select name="done"><option value="0" selected>No</option><option value="1">Yes</option>"#)
    );
    assert!(
        form.contains(r#"<select name="urgent"><option value="0">No</option><option value="1" selected>Yes</option>"#)
    );
    // Tick, untick (what the page's script sends).
    let tick = |v: &'static str| [("_field", "done"), ("_value", v)];
    assert_eq!(demo.form("/a/todo/set/task/1", Some(&admin), &tick("1")).await.status, StatusCode::NO_CONTENT);
    assert_eq!(demo.row("todo", "task", 1).await.unwrap()["fields"]["done"], true);
    assert_eq!(demo.get("/a/todo/v/open", Some(&admin)).await.body.matches(r#"<li class="check-item"#).count(), 0);
    demo.form("/a/todo/set/task/2", Some(&admin), &tick("0")).await;
    assert_eq!(demo.row("todo", "task", 2).await.unwrap()["fields"]["done"], false);
    // Read-only: the boxes are disabled, and changes are refused.
    let page = demo.get("/a/todo/v/list", Some(&user)).await.body;
    assert!(page.contains(r#"type="checkbox" checked disabled"#));
    assert_eq!(demo.form("/a/todo/set/task/1", Some(&user), &tick("0")).await.status, StatusCode::FORBIDDEN);
}

/// A config change that would leave the data wrong or apart stops the start,
/// before the database is touched; firerow starts again once it is undone.
#[test]
fn a_database_that_does_not_fit_the_config_is_refused() {
    let demo = Demo::example("events");
    let config = demo._dir.path().join("events.yaml");
    let yaml = std::fs::read_to_string(&config).unwrap();
    let changed = yaml
        .replace("          website: ", "          site_url: ")
        .replace("\"{website}\"", "\"{site_url}\"")
        .replace("budget: { type: number,", "budget: { type: string,");
    std::fs::write(&config, &changed).unwrap();
    let err = firerow::open(&config).err().expect("refused").to_string();
    assert!(err.contains("does not fit the config (2 errors above), nothing was changed"), "{err}");

    let report = {
        let cfg = firerow::config::Config::load(&config).unwrap();
        let conn = firerow::check::open_existing(&cfg.database).unwrap().unwrap();
        firerow::check::database(&conn, &cfg).unwrap()
    };
    let text = report.lines(&[firerow::check::Level::Error]);
    assert!(
        text.contains("events.site.website: no longer in the config (3 values), and 'site_url' is new: renamed?"),
        "{text}"
    );
    assert!(text.contains("events.year.budget: the column stores numbers but the field is now a string"), "{text}");

    std::fs::write(&config, &yaml).unwrap();
    assert!(firerow::open(&config).is_ok());
}

/// The owner link is named like any link in views: shown under items,
/// grouped on, sorted on.
#[tokio::test]
async fn views_show_group_and_sort_on_the_owner_link() {
    let demo = Demo::with(
        r#"
apps:
  pack:
    users: { admin: write, user: read }
    tables:
      box:
        display: "{name}"
        fields: { name: string }
      item:
        display: "{name}"
        links:
          box: { to: box, owner: true, reverse: items, label: Box }
        fields:
          name: string
          packed: bool
    views:
      packing: { type: checklist, table: item, field: packed, fields: [box], group: box }
      items: { type: list, table: item, columns: [display, box], sort: box, desc: true }
      boxes: { type: split, table: item, fields: [box], group: box }
      tree: { type: tree, path: [box, items], fields: { item: [name, box] } }
"#,
        "pack:\n  box:\n    - { _id: b, name: Kitchen }\n    - { _id: a, name: Attic }\n  item:\n    - { box: b, name: Pan }\n    - { box: a, name: Lamp }\n    - { box: b, name: Knife }\n",
    );
    let admin = demo.login("admin").await;
    let page = demo.get("/a/pack/v/packing", Some(&admin)).await.body;
    // Groups by owner, ordered by label (Attic, then Kitchen), with counts.
    let (attic, kitchen) = (page.find("Attic").unwrap(), page.find("Kitchen").unwrap());
    assert!(attic < kitchen, "{page}");
    assert!(page.contains(r#"<span class="meta"><span class="k">Box</span>Kitchen</span>"#), "{page}");
    // One group: only its rows.
    let page = demo.get("/a/pack/v/packing?g=1", Some(&admin)).await.body;
    assert!(page.contains("Pan") && page.contains("Knife") && !page.contains(">Lamp<"), "{page}");
    // Sorted on the owner (its id), descending: Attic (2) first.
    let page = demo.get("/a/pack/v/items", Some(&admin)).await.body;
    assert!(page.find(">Lamp<").unwrap() < page.find(">Pan<").unwrap(), "{page}");
    assert!(page.contains(r#"aria-sort="descending">Box</th>"#), "{page}");
    for v in ["boxes", "tree"] {
        let res = demo.get(&format!("/a/pack/v/{v}"), Some(&admin)).await;
        assert_eq!(res.status, StatusCode::OK, "{v}");
        assert!(res.body.contains("Kitchen"), "{v}");
    }
}

/// Totals under a list: over the rows shown (its filter, its group), with
/// the fields' decimals and display.
#[tokio::test]
async fn lists_show_totals() {
    let demo = Demo::with(
        r#"
apps:
  money:
    users: { admin: write, user: read }
    tables:
      expense:
        display: "{label}"
        fields:
          label: string
          amount: { type: number, decimals: 2, display: "{value} €" }
          paid: date
          kind: { type: enum, values: [food, travel] }
    views:
      all:
        type: list
        table: expense
        columns: [display, amount, paid, kind]
        totals: { display: count, amount: [sum, mean, max], paid: [min, max], kind: distinct }
        group: kind
      board:
        type: board
        table: expense
        column: kind
        totals: { amount: [sum, max], paid: distinct }
"#,
        "money:\n  expense:\n    - { label: Lunch, amount: 12.5, paid: 2026-03-02, kind: food }\n    - { label: Train, amount: 80, paid: 2026-02-10, kind: travel }\n    - { label: Dinner, amount: 30, kind: food }\n",
    );
    let admin = demo.login("admin").await;
    let page = demo.get("/a/money/v/all", Some(&admin)).await.body;
    let foot = &page[page.find("<tfoot>").expect("a totals row")..page.find("</tfoot>").unwrap()];
    let total = |kind: &str| {
        let start = foot.find(&format!(r#"data-total="{kind}""#)).unwrap_or_else(|| panic!("{kind}: {foot}"));
        let v = &foot[start..];
        let v = &v[v.find(r#"<span class="v">"#).unwrap() + 16..];
        v[..v.find("</span></div>").unwrap()].to_string()
    };
    assert_eq!(total("count"), "3");
    assert_eq!(total("distinct"), "2");
    assert_eq!(total("sum"), "122.50 €");
    assert_eq!(total("mean"), "40.83 €");
    // What the page's script needs to compute them again after filtering.
    assert!(
        foot.contains("data-total=\"sum\" data-places=\"6\" data-decimals=\"2\" data-tpl=\"\u{e000} €\""),
        "{foot}"
    );
    // Max of the amounts, then min and max of the dates (empty dates skipped).
    let maxes: Vec<&str> = foot.match_indices(r#"data-total="max""#).map(|(i, _)| &foot[i..]).collect();
    assert!(maxes[0].contains("80.00 €"), "{foot}");
    assert!(foot[foot.find(r#"data-total="min""#).unwrap()..].contains("2026-02-10"), "{foot}");
    assert!(maxes[1].contains("2026-03-02"), "{foot}");
    // One group: its rows only.
    let page = demo.get("/a/money/v/all?g=food", Some(&admin)).await.body;
    let foot = &page[page.find("<tfoot>").unwrap()..];
    assert!(foot.contains(r#"<span class="k">Total</span> <span class="v">42.50 €</span>"#), "{foot}");
    // No totals: no row.
    assert!(!demo.get("/a/money/t/expense", Some(&admin)).await.body.contains("<tfoot>"));

    // A board: the totals of each column in its head, each card's values
    // (hidden) for the page's script.
    let page = demo.get("/a/money/v/board", Some(&admin)).await.body;
    let col = |value: &str| {
        let start = page.find(&format!(r#"data-value="{value}""#)).unwrap();
        let end = page[start..].find("</ul>").unwrap();
        page[start..start + end].to_string()
    };
    let food = col("food");
    assert!(food.contains(r#"<span class="k">Total</span> <span class="v">42.50 €</span>"#), "{food}");
    assert!(food.contains(r#"<span class="k">Max</span> <span class="v">30.00 €</span>"#), "{food}");
    assert!(food.contains(r#"<span class="k">Distinct</span> <span class="v">1</span>"#), "{food}");
    assert!(food.contains(r#"<span class="tv" hidden data-k="0" data-raw="12.5">12.50 €</span>"#), "{food}");
    assert!(col("travel").contains(r#"<span class="v">80.00 €</span>"#));
}

/// Behind an HTTPS proxy, the session cookie is `Secure`.
#[tokio::test]
async fn session_cookies_are_secure_behind_https() {
    let demo = Demo::new();
    let login = |proto: Option<&'static str>| {
        let mut req = Request::post("/login").header(header::CONTENT_TYPE, "application/x-www-form-urlencoded");
        if let Some(p) = proto {
            req = req.header("x-forwarded-proto", p);
        }
        req.body(Body::from("username=admin&password=admin")).unwrap()
    };
    let cookie = demo.send(login(None)).await.cookie.unwrap();
    assert!(!cookie.contains("Secure"), "{cookie}");
    assert!(cookie.contains("; Max-Age=2592000"), "30 days at most: {cookie}");
    let cookie = demo.send(login(Some("https"))).await.cookie.unwrap();
    assert!(cookie.ends_with("; Secure"), "{cookie}");
}
