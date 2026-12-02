//! TMDB enrichment against a mock server: search, season lookup, caching and failure fallback.

mod common;

use common::*;
use wiremock::matchers::{header, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn config(s: &Sandbox, url: &str, key: Option<&str>) {
    let key = key
        .map(|k| format!("tmdb_api_key = \"{k}\"\n"))
        .unwrap_or_default();
    s.write_config(
        "action = \"hardlink\"",
        &format!(
            "[metadata]\n{key}tmdb_url = \"{url}\"\nbooks_url = \"\"\n\n[[watch]]\ninput = \"$IN\"\noutput = \"$OUT\"\nkind = \"auto\"\n"
        ),
    );
}

async fn mount_got(server: &MockServer, expect: u64) {
    Mock::given(method("GET"))
        .and(path("/search/tv"))
        .and(query_param("query", "Game of Thrones"))
        .and(query_param("api_key", "k3y"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "results": [
                {"id": 99, "name": "Game of Thrones: A Making Of", "first_air_date": "2019-01-01"},
                {"id": 1399, "name": "Game of Thrones", "original_name": "Game of Thrones", "first_air_date": "2011-04-17"}
            ]
        })))
        .expect(expect)
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path("/tv/1399/season/1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "episodes": [
                {"episode_number": 1, "name": "Winter Is Coming", "air_date": "2011-04-17"},
                {"episode_number": 2, "name": "The Kingsroad", "air_date": "2011-04-24"}
            ]
        })))
        .expect(expect)
        .mount(server)
        .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tv_episode_titles_and_cache() {
    let server = MockServer::start().await;
    mount_got(&server, 1).await;
    let s = Sandbox::new();
    config(&s, &server.uri(), Some("k3y"));
    s.file("game.of.thrones.s01e01.720p.hdtv.x264-ctu.mkv", b"1");
    s.file("Game.of.Thrones.S01E01E02.1080p.mkv", b"2");

    // Two dry runs: the second one is answered from the on-disk cache (expect(1) above).
    for _ in 0..2 {
        let o = s.afrs(&["run", "--action", "test"]);
        assert_ok(&o);
        let out = stdout(&o);
        assert!(
            out.contains(
                "Game of Thrones (2011)/Season 01/Game of Thrones - S01E01 - Winter Is Coming.mkv"
            ),
            "{out}"
        );
        assert!(
            out.contains("Game of Thrones - S01E01-E02 - Winter Is Coming & The Kingsroad.mkv"),
            "{out}"
        );
    }
    assert!(
        std::fs::read_dir(s.root().join("config/cache"))
            .unwrap()
            .count()
            >= 2
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn movie_canonical_title_with_bearer_token() {
    let server = MockServer::start().await;
    let token = format!("eyJ{}", "a".repeat(60));
    Mock::given(method("GET"))
        .and(path("/search/movie"))
        .and(query_param("query", "Leon The Professional"))
        .and(query_param("year", "1994"))
        .and(header("authorization", format!("Bearer {token}").as_str()))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "results": [{"id": 101, "title": "Léon: The Professional", "release_date": "1994-09-14"}]
        })))
        .expect(1)
        .mount(&server)
        .await;
    let s = Sandbox::new();
    config(&s, &server.uri(), Some(&token));
    s.file("Leon.The.Professional.1994.EXTENDED.1080p.mkv", b"1");
    assert_ok(&s.afrs(&["run"]));
    assert_eq!(
        s.library(),
        ["Léon - The Professional (1994)/Léon - The Professional (1994).mkv"]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unrelated_results_are_not_used() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/search/movie"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "results": [
                {"id": 1, "title": "Something Else Entirely", "release_date": "1999-01-01"},
                {"id": 2, "title": "The Matrix", "release_date": "2021-12-22"}
            ]
        })))
        .mount(&server)
        .await;
    let s = Sandbox::new();
    config(&s, &server.uri(), Some("k3y"));
    s.file("The.Matrix.1999.1080p.mkv", b"1");
    assert_ok(&s.afrs(&["run"]));
    // The only name match is 22 years off, so the parsed name is kept.
    assert_eq!(s.library(), ["The Matrix (1999)/The Matrix (1999).mkv"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_key_means_no_requests() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&server)
        .await;
    let s = Sandbox::new();
    config(&s, &server.uri(), None);
    s.file("game.of.thrones.s01e01.720p.hdtv.x264-ctu.mkv", b"1");
    assert_ok(&s.afrs(&["run"]));
    assert_eq!(
        s.library(),
        ["Game of Thrones/Season 01/Game of Thrones - S01E01.mkv"]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn server_errors_fall_back_to_offline_names() {
    for status in [429, 500] {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            // `Retry-After: 0` keeps the retries of 429 fast.
            .respond_with(ResponseTemplate::new(status).insert_header("Retry-After", "0"))
            .mount(&server)
            .await;
        let s = Sandbox::new();
        config(&s, &server.uri(), Some("k3y"));
        s.file("game.of.thrones.s01e01.720p.hdtv.x264-ctu.mkv", b"1");
        s.file("The.Matrix.1999.1080p.mkv", b"2");
        let o = s.afrs(&["run"]);
        assert_ok(&o);
        assert_eq!(
            s.library(),
            [
                "Game of Thrones/Season 01/Game of Thrones - S01E01.mkv",
                "The Matrix (1999)/The Matrix (1999).mkv"
            ],
            "status {status}"
        );
        assert!(
            stderr(&o).contains("metadata lookup failed"),
            "{}",
            stderr(&o)
        );
        // Errors are not cached.
        assert!(
            !s.root().join("config/cache").exists()
                || std::fs::read_dir(s.root().join("config/cache"))
                    .unwrap()
                    .count()
                    == 0
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rate_limit_is_retried() {
    let server = MockServer::start().await;
    // The first request is rate limited, the retry succeeds.
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(429).insert_header("Retry-After", "0"))
        .up_to_n_times(1)
        .expect(1)
        .mount(&server)
        .await;
    mount_got(&server, 1).await;
    let s = Sandbox::new();
    config(&s, &server.uri(), Some("k3y"));
    s.file("game.of.thrones.s01e01.720p.hdtv.x264-ctu.mkv", b"1");
    let o = s.afrs(&["run"]);
    assert_ok(&o);
    assert!(
        !stderr(&o).contains("metadata lookup failed"),
        "{}",
        stderr(&o)
    );
    assert_eq!(
        s.library(),
        ["Game of Thrones (2011)/Season 01/Game of Thrones - S01E01 - Winter Is Coming.mkv"]
    );
}
