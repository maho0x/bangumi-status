//! The operator console end to end: sessions, probe self-service, quotas,
//! CSRF, admin rights, signatures, Telegram linking and OAuth sharing.

mod common;

use std::net::SocketAddr;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::extract::connect_info::MockConnectInfo;
use axum::http::{Request, StatusCode};
use bgs_aggregator::auth::hash_token;
use bgs_aggregator::config::Config;
use bgs_aggregator::console::oauth::{OAuth, User};
use bgs_aggregator::console::{self, bot, probes};
use bgs_aggregator::http::{self, App};
use bgs_aggregator::monitor::Monitor;
use bgs_aggregator::status::StatusService;
use bgs_aggregator::store::SealedTokens;
use bgs_core::engine::{Params, Standing};
use bgs_proto::Kind;
use bgs_proto::console::{ConsoleProbe, IssuedToken, LinkCode, Me, SignatureEntry};
use bgs_proto::v2::{Credential, HttpFacts, Observation, Plan, Report, Timing};
use http_body_util::BodyExt;
use tower::ServiceExt;

const HOST: &str = "status.test";
const ORIGIN: &str = "http://status.test";

async fn send(app: &Router, req: Request<Body>) -> (StatusCode, Vec<u8>) {
    let res = app.clone().oneshot(req).await.unwrap();
    let code = res.status();
    (code, res.into_body().collect().await.unwrap().to_bytes().to_vec())
}

fn get(path: &str, session: &str) -> Request<Body> {
    Request::get(path)
        .header("host", HOST)
        .header("cookie", format!("bgs_session={session}"))
        .body(Body::empty())
        .unwrap()
}

fn write(method: &str, path: &str, session: &str, origin: Option<&str>, body: serde_json::Value) -> Request<Body> {
    let mut r = Request::builder()
        .method(method)
        .uri(path)
        .header("host", HOST)
        .header("cookie", format!("bgs_session={session}"))
        .header("content-type", "application/json");
    if let Some(o) = origin {
        r = r.header("origin", o);
    }
    r.body(Body::from(body.to_string())).unwrap()
}

fn plan(token: &str) -> Request<Body> {
    Request::get("/api/v2/probe/plan").header("authorization", format!("Bearer {token}")).body(Body::empty()).unwrap()
}

#[tokio::test]
async fn operators_manage_their_probes() {
    let db = scratch_db!();
    let store = db.store.clone();
    let now = bgs_aggregator::now();
    let cfg = Config {
        public_url: ORIGIN.into(),
        ingest_secret: Some("legacy".into()),
        token_prefixes: vec![("pc-token".into(), "pc-".into())],
        oauth_client_id: Some("bgm1".into()),
        oauth_client_secret: Some("s".into()),
        admin_bgm_user_ids: vec![1],
        app_secret_key: Some([9; 32]),
        probe_image: "img:latest".into(),
        max_probes_per_operator: 2,
        ..Config::default()
    };
    store.ensure_partitions(now, 2).await.unwrap();
    let monitor = Monitor::start(store.clone(), Params::default(), now).await.unwrap();
    let status = StatusService::new(store.clone(), monitor.clone(), None);
    let notifier = bgs_aggregator::notify::start(&cfg, store.clone(), monitor.clone(), status.clone()).unwrap();
    let app: Arc<App> = App::new(cfg, store.clone(), monitor.clone(), status, notifier, 0);
    let router = http::router(app.clone()).layer(MockConnectInfo(SocketAddr::from(([127, 0, 0, 1], 1))));

    // Slugs avoid legacy namespaces and taken names.
    assert_eq!(probes::assign_slug(&app, "PC", 7).await.unwrap(), "u7");
    assert_eq!(probes::assign_slug(&app, "Bob_the.Builder", 8).await.unwrap(), "bob-the-builder");
    let alice = store.insert_operator(1, "alice", "Alice", "alice", false, now).await.unwrap();
    let bob = store.insert_operator(2, "bob", "Bob", "bob", false, now).await.unwrap();
    assert_eq!(probes::assign_slug(&app, "alice", 9).await.unwrap(), "u9");
    for (op, token) in [(&alice, "sa"), (&bob, "sb")] {
        store.create_session(&hash_token(token), op.id, now, now + 3600).await.unwrap();
    }

    // Sessions.
    assert_eq!(send(&router, get("/api/console/me", "nope")).await.0, StatusCode::UNAUTHORIZED);
    let (code, body) = send(&router, get("/api/console/me", "sb")).await;
    assert_eq!(code, StatusCode::OK);
    let me: Me = serde_json::from_slice(&body).unwrap();
    assert_eq!((me.operator.slug.as_str(), me.operator.admin, me.oauth_stored), ("bob", false, false));

    // Writes need a same-site Origin.
    let new = serde_json::json!({ "suffix": "tokyo", "region": "JP" });
    for origin in [None, Some("https://evil.example")] {
        let (code, _) = send(&router, write("POST", "/api/console/probes", "sb", origin, new.clone())).await;
        assert_eq!(code, StatusCode::FORBIDDEN);
    }
    let (code, body) = send(&router, write("POST", "/api/console/probes", "sb", Some(ORIGIN), new.clone())).await;
    assert_eq!(code, StatusCode::CREATED, "{}", String::from_utf8_lossy(&body));
    let issued: IssuedToken = serde_json::from_slice(&body).unwrap();
    assert_eq!((issued.probe.as_str(), issued.region.as_str()), ("bob-tokyo", "jp"));
    assert!(issued.docker.contains("PROBE_TOKEN=bgsp_") && issued.docker.ends_with(" img:latest"));
    // The token alone names the probe; AGG_URL only because this aggregator
    // is not the default one.
    assert!(!issued.docker.contains("PROBE_ID") && !issued.docker.contains("REGION"));
    assert!(issued.docker.contains(&format!(" -e AGG_URL={ORIGIN} ")));
    assert_eq!(issued.env, format!("AGG_URL={ORIGIN}\nPROBE_TOKEN={}\n", issued.token));
    assert_eq!(
        issued.install,
        format!("curl -fsSL {ORIGIN}/install-probe.sh | sudo PROBE_TOKEN={} bash", issued.token)
    );
    assert!(issued.issued_at >= now);
    assert_eq!(monitor.standing("bob-tokyo"), Standing::Probation);
    // Duplicate, bad input, quota.
    let (code, _) = send(&router, write("POST", "/api/console/probes", "sb", Some(ORIGIN), new.clone())).await;
    assert_eq!(code, StatusCode::BAD_REQUEST);
    for bad in [serde_json::json!({"suffix": "-x", "region": "jp"}), serde_json::json!({"suffix": "x", "region": "zz"})]
    {
        assert_eq!(
            send(&router, write("POST", "/api/console/probes", "sb", Some(ORIGIN), bad)).await.0,
            StatusCode::BAD_REQUEST
        );
    }
    let second = serde_json::json!({ "suffix": "osaka", "region": "jp" });
    assert_eq!(
        send(&router, write("POST", "/api/console/probes", "sb", Some(ORIGIN), second)).await.0,
        StatusCode::CREATED
    );
    let third = serde_json::json!({ "suffix": "kobe", "region": "jp" });
    assert_eq!(
        send(&router, write("POST", "/api/console/probes", "sb", Some(ORIGIN), third)).await.0,
        StatusCode::FORBIDDEN
    );

    // The issued token fetches a plan for exactly that probe, which tells a
    // probe holding only the token who it is.
    let (code, body) = send(&router, plan(&issued.token)).await;
    assert_eq!(code, StatusCode::OK);
    let p: Plan = serde_json::from_slice(&body).unwrap();
    assert_eq!((p.probe.as_deref(), p.region.as_deref()), (Some("bob-tokyo"), Some("jp")));
    let (_, body) = send(&router, plan_for(&issued.token, "bob-osaka")).await;
    let p: Plan = serde_json::from_slice(&body).unwrap();
    assert_eq!(p.probe.as_deref(), Some("bob-tokyo"), "a console token's own probe wins over ?probe=");

    // Unnamed probes take the first free <region>-<n>.
    for want in ["alice-de-1", "alice-de-2"] {
        let (code, body) = send(
            &router,
            write(
                "POST",
                "/api/console/probes",
                "sa",
                Some(ORIGIN),
                serde_json::json!({ "suffix": " ", "region": "DE" }),
            ),
        )
        .await;
        assert_eq!(code, StatusCode::CREATED, "{}", String::from_utf8_lossy(&body));
        assert_eq!(serde_json::from_slice::<IssuedToken>(&body).unwrap().probe, want);
    }
    let (_, body) =
        send(&router, write("POST", "/api/console/probes", "sa", Some(ORIGIN), serde_json::json!({ "region": "de" })))
            .await;
    assert_eq!(serde_json::from_slice::<IssuedToken>(&body).unwrap().probe, "alice-de-3", "suffix may be absent");

    // The installer defaults to this aggregator.
    let (code, body) = send(&router, Request::get("/install-probe.sh").body(Body::empty()).unwrap()).await;
    let script = String::from_utf8(body).unwrap();
    assert_eq!(code, StatusCode::OK);
    assert!(script.starts_with("#!/usr/bin/env bash") && script.contains(&format!("\nDEFAULT_AGG_URL={ORIGIN}\n")));
    let (code, body) = send(&router, get("/api/console/probes", "sb")).await;
    assert_eq!(code, StatusCode::OK);
    let list: Vec<ConsoleProbe> = serde_json::from_slice(&body).unwrap();
    assert_eq!(list.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), ["bob-osaka", "bob-tokyo"]);
    assert!(list.iter().all(|p| p.standing == "probation" && p.has_token && !p.online && !p.signed_in));

    // A probe that reports a cookie-signed-in check shows as signed in; one
    // that reports only public pages does not.
    let report = |probe: &str, signed_in: bool| {
        let obs = |domain: &str, kind: Kind, credential: Credential| Observation {
            domain: domain.into(),
            kind,
            ts: bgs_aggregator::now(),
            http: Some(HttpFacts { code: 200, location: None, body_len: 2048 }),
            timing: Timing { ttfb_ms: Some(120), total_ms: 150 },
            matched: if credential == Credential::Cookie { vec!["logout".into()] } else { vec![] },
            credential,
            cred_fp: (credential == Credential::Cookie).then(|| "0123456789abcdef".into()),
            ..Observation::default()
        };
        let mut results = vec![obs("bgm.tv", Kind::Guest, Credential::None)];
        if signed_in {
            results.push(obs("bgm.tv", Kind::Auth, Credential::Cookie));
        }
        Report {
            probe: probe.into(),
            region: "jp".into(),
            version: "2.1.0".into(),
            target: "x86_64-unknown-linux-musl".into(),
            plan_rev: 0,
            results,
        }
    };
    let osaka_token = {
        let (_, body) =
            send(&router, write("POST", "/api/console/probes/osaka/rotate", "sb", Some(ORIGIN), serde_json::json!({})))
                .await;
        serde_json::from_slice::<IssuedToken>(&body).unwrap().token
    };
    // The legacy shared secret still works for any probe, but only the
    // probe's own token counts as the token being in use.
    let send_report = |token: &str, r: &Report| {
        Request::post("/api/v2/probe/report")
            .header("authorization", format!("Bearer {token}"))
            .header("content-type", "application/json")
            .body(Body::from(serde_json::to_vec(r).unwrap()))
            .unwrap()
    };
    assert_eq!(send(&router, send_report("legacy", &report("bob-osaka", false))).await.0, StatusCode::OK);
    let (_, body) = send(&router, get("/api/console/probes", "sb")).await;
    let list: Vec<ConsoleProbe> = serde_json::from_slice(&body).unwrap();
    let osaka = list.iter().find(|p| p.name == "bob-osaka").unwrap();
    assert!(osaka.online && osaka.token_seen == 0, "{osaka:?}");
    for (token, r) in [(&issued.token, report("bob-tokyo", true)), (&osaka_token, report("bob-osaka", false))] {
        let req = Request::post("/api/v2/probe/report")
            .header("authorization", format!("Bearer {token}"))
            .header("content-type", "application/json")
            .body(Body::from(serde_json::to_vec(&r).unwrap()))
            .unwrap();
        let (code, body) = send(&router, req).await;
        assert_eq!(code, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    }
    let (_, body) = send(&router, get("/api/console/probes", "sb")).await;
    let list: Vec<ConsoleProbe> = serde_json::from_slice(&body).unwrap();
    let signed: Vec<_> = list.iter().map(|p| (p.name.as_str(), p.online, p.signed_in)).collect();
    assert_eq!(signed, [("bob-osaka", true, false), ("bob-tokyo", true, true)]);
    assert!(list.iter().all(|p| p.token_seen >= now), "{list:?}");

    // Others' probes are off limits; rotation revokes the old token.
    assert_eq!(
        send(&router, write("POST", "/api/console/probes/bob-tokyo/rotate", "sa", Some(ORIGIN), serde_json::json!({})))
            .await
            .0,
        StatusCode::OK,
        "admins may"
    );
    let carol = store.insert_operator(3, "carol", "Carol", "carol", false, now).await.unwrap();
    store.create_session(&hash_token("sc"), carol.id, now, now + 3600).await.unwrap();
    assert_eq!(
        send(&router, write("POST", "/api/console/probes/bob-tokyo/rotate", "sc", Some(ORIGIN), serde_json::json!({})))
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    let (code, body) =
        send(&router, write("POST", "/api/console/probes/tokyo/rotate", "sb", Some(ORIGIN), serde_json::json!({})))
            .await;
    assert_eq!(code, StatusCode::OK, "a bare suffix resolves to the operator's probe");
    let rotated: IssuedToken = serde_json::from_slice(&body).unwrap();
    assert_eq!(send(&router, plan(&issued.token)).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(send(&router, plan(&rotated.token)).await.0, StatusCode::OK);

    // Retiring revokes and disables; the quota frees up.
    assert_eq!(
        send(&router, write("DELETE", "/api/console/probes/bob-tokyo", "sb", Some(ORIGIN), serde_json::json!({})))
            .await
            .0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(send(&router, plan(&rotated.token)).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(monitor.standing("bob-tokyo"), Standing::Disabled);
    let third = serde_json::json!({ "suffix": "kobe", "region": "jp" });
    assert_eq!(
        send(&router, write("POST", "/api/console/probes", "sb", Some(ORIGIN), third)).await.0,
        StatusCode::CREATED
    );

    // Admin endpoints.
    assert_eq!(send(&router, get("/api/console/admin/probes", "sb")).await.0, StatusCode::FORBIDDEN);
    assert_eq!(send(&router, get("/api/console/admin/probes", "sa")).await.0, StatusCode::OK);
    let sig = serde_json::json!({ "name": "cf_502", "applies": "html", "all": ["Bad Gateway", "cloudflare"], "builtin": false });
    assert_eq!(
        send(&router, write("POST", "/api/console/admin/signatures", "sa", Some(ORIGIN), sig.clone())).await.0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        send(&router, write("POST", "/api/console/admin/signatures", "sb", Some(ORIGIN), sig)).await.0,
        StatusCode::FORBIDDEN
    );
    let (_, body) = send(&router, get("/api/console/admin/signatures", "sa")).await;
    let sigs: Vec<SignatureEntry> = serde_json::from_slice(&body).unwrap();
    let cf = sigs.iter().find(|s| s.name == "cf_502").unwrap();
    assert_eq!((cf.builtin, cf.all.clone()), (false, vec!["bad gateway".to_string(), "cloudflare".to_string()]));
    assert!(sigs.iter().any(|s| s.builtin));
    let (code, body) = send(&router, plan_for("legacy", "x")).await;
    assert_eq!(code, StatusCode::OK);
    let p: Plan = serde_json::from_slice(&body).unwrap();
    assert!(p.signatures.iter().any(|s| s.name == "cf_502"), "new signatures reach probes in the next plan");
    assert_eq!((p.probe.as_deref(), p.region), (Some("x"), None), "legacy tokens: the asked id, no region yet");
    let update = serde_json::json!({ "standing": "active" });
    assert_eq!(
        send(&router, write("POST", "/api/console/admin/probes/bob-osaka", "sa", Some(ORIGIN), update)).await.0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(monitor.standing("bob-osaka"), Standing::Active);
    // Owners are named by Bangumi user id only; slugs are probe-name prefixes.
    let owner = |who: &str| {
        let body = serde_json::json!({ "operator": who });
        write("POST", "/api/console/admin/probes/bob-osaka", "sa", Some(ORIGIN), body)
    };
    let owner_of = async |name: &str| {
        let p = store.probe_row(name).await.unwrap().unwrap();
        (p.operator_id, p.pending_owner_bgm_id)
    };
    assert_eq!(send(&router, owner("1")).await.0, StatusCode::NO_CONTENT);
    assert_eq!(owner_of("bob-osaka").await, (Some(alice.id), None));
    for bad in ["bob", "-2", "1.5"] {
        assert_eq!(send(&router, owner(bad)).await.0, StatusCode::BAD_REQUEST, "{bad}");
    }
    assert_eq!(owner_of("bob-osaka").await, (Some(alice.id), None), "a refused owner changes nothing");
    // Someone who never signed in: promised, and theirs at first sign-in.
    assert_eq!(send(&router, owner("999")).await.0, StatusCode::NO_CONTENT);
    assert_eq!(owner_of("bob-osaka").await, (None, Some(999)));
    let (_, body) = send(&router, get("/api/console/admin/probes", "sa")).await;
    let listed: Vec<ConsoleProbe> = serde_json::from_slice(&body).unwrap();
    assert_eq!(listed.iter().find(|p| p.name == "bob-osaka").unwrap().pending_owner, Some(999));
    let dave = User { id: 999, username: "dave".into(), nickname: "Dave".into() };
    let dave = console::sign_in(&app, &dave, now).await.unwrap();
    assert_eq!(owner_of("bob-osaka").await, (Some(dave.id), None), "claimed at first sign-in");
    assert!(dave.share_oauth, "new operators hand their OAuth token to their probes by default");
    let again = console::sign_in(&app, &User { id: 2, username: "bob".into(), nickname: "Bob".into() }, now).await;
    assert!(!again.unwrap().share_oauth, "signing in again keeps an operator's choice");
    assert_eq!(send(&router, owner("")).await.0, StatusCode::NO_CONTENT);
    assert_eq!(owner_of("bob-osaka").await, (None, None), "empty releases");
    assert_eq!(send(&router, owner("999")).await.0, StatusCode::NO_CONTENT);
    assert_eq!(owner_of("bob-osaka").await, (Some(dave.id), None), "existing operators get it at once");
    assert_eq!(send(&router, owner(" 2 ")).await.0, StatusCode::NO_CONTENT);
    assert_eq!(owner_of("bob-osaka").await, (Some(bob.id), None));

    // Telegram linking: no bot running → unavailable; then a one-time code.
    let link = || write("POST", "/api/console/telegram/link", "sb", Some(ORIGIN), serde_json::json!({}));
    assert_eq!(send(&router, link()).await.0, StatusCode::SERVICE_UNAVAILABLE);
    app.console.bot_username.set("bgs_test_bot".into()).unwrap();
    let (code, body) = send(&router, link()).await;
    assert_eq!(code, StatusCode::OK);
    let code: LinkCode = serde_json::from_slice(&body).unwrap();
    assert_eq!(code.link.as_deref(), Some(format!("https://t.me/bgs_test_bot?start={}", code.code).as_str()));
    assert!(bot::respond(&app, "555", "/probes").await.contains("还没有绑定"));
    let reply = bot::respond(&app, "555", &format!("/start {}", code.code.to_lowercase())).await;
    assert!(reply.contains("已绑定运营者 <b>bob</b>"), "{reply}");
    assert!(bot::respond(&app, "556", &format!("/start {}", code.code)).await.contains("无效"), "single use");
    let listing = bot::respond(&app, "555", "/probes@bgs_test_bot").await;
    assert!(listing.contains("<code>bob-osaka</code>") && listing.contains("试用期"), "{listing}");
    assert!(listing.contains("仅公开页面") && listing.contains("登录态检测中"), "{listing}");
    let created = bot::respond(&app, "555", "/new nara jp").await;
    assert!(created.contains("每位运营者最多 2 个探针"), "{created}");
    assert!(bot::respond(&app, "555", "/remove kobe").await.contains("已停用探针 <code>bob-kobe</code>"));
    let created = bot::respond(&app, "555", "/new nara jp").await;
    assert!(created.contains("<code>bob-nara</code>") && created.contains("PROBE_TOKEN=bgsp_"), "{created}");
    assert!(!created.contains("PROBE_ID"), "{created}");
    assert!(
        created.contains("BGM_COOKIE=&#39;&lt;Cookie&gt;&#39; BGM_USER_AGENT=&#39;&lt;浏览器 UA&gt;&#39; bash"),
        "{created}"
    );
    assert!(
        created.contains(
            "-e &#39;BGM_COOKIE=&lt;Cookie&gt;&#39; -e &#39;BGM_USER_AGENT=&lt;浏览器 UA&gt;&#39; img:latest"
        ),
        "{created}"
    );
    assert_eq!(store.probe_chat("bob-nara").await.unwrap().as_deref(), Some("555"));
    // Reissuing for a probe that already runs signed-in checks: the plain
    // command, since the installer keeps its cookie.
    let rotated = bot::respond(&app, "555", "/rotate tokyo").await;
    assert!(rotated.contains("<code>bob-tokyo</code>") && rotated.contains("已重新启用"), "retired, {rotated}");
    assert!(rotated.contains("Cookie、UA 等其他设置都会保留") && !rotated.contains("&lt;Cookie&gt;"), "{rotated}");
    bot::respond(&app, "555", "/mute").await;
    assert_eq!(store.probe_chat("bob-nara").await.unwrap(), None, "muted operators get no DMs");

    // Sharing an OAuth token with probes needs one stored.
    let share =
        || write("POST", "/api/console/settings", "sb", Some(ORIGIN), serde_json::json!({ "share_oauth": true }));
    assert_eq!(send(&router, share()).await.0, StatusCode::BAD_REQUEST);
    let sealer = app.console.sealer.as_ref().unwrap();
    let sealed = SealedTokens {
        operator_id: bob.id,
        access: sealer.seal("bob-access").unwrap(),
        refresh: sealer.seal("bob-refresh").unwrap(),
        expires_at: now + 7 * 86_400,
    };
    store.save_oauth(&sealed, now).await.unwrap();
    assert_eq!(send(&router, share()).await.0, StatusCode::NO_CONTENT);
    let nara: String = created
        .split("PROBE_TOKEN=")
        .nth(1)
        .unwrap()
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
        .collect();
    let (_, body) = send(&router, plan(&nara)).await;
    assert_eq!(serde_json::from_slice::<Plan>(&body).unwrap().bearer.as_deref(), Some("bob-access"));
    let (_, body) = send(&router, plan_for("legacy", "bob-nara")).await;
    assert_eq!(serde_json::from_slice::<Plan>(&body).unwrap().bearer, None, "shared secrets never get it");

    // Disabling an operator ends their sessions and their probes' votes.
    let off = serde_json::json!({ "status": "disabled" });
    let path = format!("/api/console/admin/operators/{}", bob.id);
    assert_eq!(send(&router, write("POST", &path, "sa", Some(ORIGIN), off)).await.0, StatusCode::NO_CONTENT);
    assert_eq!(send(&router, get("/api/console/me", "sb")).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(send(&router, plan(&nara)).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(monitor.standing("bob-nara"), Standing::Disabled);

    // Logout.
    let out = write("POST", "/auth/logout", "sa", Some(ORIGIN), serde_json::json!({}));
    assert_eq!(send(&router, out).await.0, StatusCode::NO_CONTENT);
    assert_eq!(send(&router, get("/api/console/me", "sa")).await.0, StatusCode::UNAUTHORIZED);

    db.drop().await;
}

fn plan_for(token: &str, probe: &str) -> Request<Body> {
    Request::get(format!("/api/v2/probe/plan?probe={probe}"))
        .header("authorization", format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap()
}

#[tokio::test]
async fn oauth_flow_against_a_fake_bangumi() {
    use axum::routing::{get, post};
    let app = Router::new()
        .route(
            "/oauth/access_token",
            post(|body: String| async move {
                let form: Vec<(String, String)> =
                    body.split('&').filter_map(|kv| kv.split_once('=')).map(|(k, v)| (k.into(), v.into())).collect();
                let get = |k: &str| form.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone()).unwrap_or_default();
                assert_eq!(get("redirect_uri"), "https%3A%2F%2Fx.test%2Fauth%2Fbangumi%2Fcallback");
                assert_eq!((get("client_id"), get("client_secret")), ("app".into(), "secret".into()));
                let ok = match get("grant_type").as_str() {
                    "authorization_code" => get("code") == "c0de",
                    "refresh_token" => get("refresh_token") == "r1",
                    _ => false,
                };
                if !ok {
                    return (StatusCode::BAD_REQUEST, r#"{"error":"invalid_grant"}"#.to_string());
                }
                (
                    StatusCode::OK,
                    r#"{"access_token":"a1","expires_in":604800,"token_type":"Bearer","scope":null,"refresh_token":"r2","user_id":42}"#
                        .into(),
                )
            }),
        )
        .route(
            "/v0/me",
            get(|h: axum::http::HeaderMap| async move {
                assert_eq!(h["authorization"], "Bearer a1");
                assert!(h["user-agent"].to_str().unwrap().starts_with("test"));
                r#"{"id":42,"username":"sai","nickname":"Sai","avatar":{}}"#
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let http = bgs_aggregator::net::http_client("test/1.0", false).unwrap();
    let o = OAuth::new(http, "app".into(), "secret".into(), "https://x.test")
        .with_endpoints(&format!("{base}/oauth/access_token"), &format!("{base}/v0/me"));
    let t = o.exchange("c0de").await.unwrap();
    assert_eq!((t.access_token.as_str(), t.refresh_token.as_str(), t.expires_in), ("a1", "r2", 604_800));
    let u = o.me(&t.access_token).await.unwrap();
    assert_eq!((u.id, u.username.as_str(), u.nickname.as_str()), (42, "sai", "Sai"));
    assert!(o.refresh("r1").await.is_ok());
    let err = o.exchange("wrong").await.unwrap_err().to_string();
    assert!(err.contains("400") && err.contains("invalid_grant"), "{err}");
}
