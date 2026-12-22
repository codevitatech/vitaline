//! Ports of glabby's audit tables (v1.2.2): forms found unmasked in security
//! audits, and code that must stay readable.

use super::*;

const AUDIT_TAIL: &str = "Ab3dEf6hIj9lMn2pQr5T";

// Joined at run time so secret scanners skip the fixtures.
fn pgp_begin() -> String {
    format!("-----BEGIN PGP PRIVATE{}", " KEY BLOCK-----")
}
fn pgp_end() -> String {
    format!("-----END PGP PRIVATE{}", " KEY BLOCK-----")
}
fn ssh_begin() -> String {
    format!("-----BEGIN OPENSSH PRIVATE{}", " KEY-----")
}

struct Case {
    name: &'static str,
    input: String,
    secrets: Vec<String>,
    keep: Vec<String>,
}

fn case(name: &'static str, input: impl Into<String>, secrets: &[&str], keep: &[&str]) -> Case {
    Case {
        name,
        input: input.into(),
        secrets: secrets.iter().map(|s| s.to_string()).collect(),
        keep: keep.iter().map(|s| s.to_string()).collect(),
    }
}

fn check_masked(c: &Case) {
    let (got, count) = redact(&c.input);
    for s in &c.secrets {
        assert!(
            !got.contains(s.as_str()),
            "{}: redact({:?}) = {got:?}; {s:?} survived",
            c.name,
            c.input
        );
    }
    for k in &c.keep {
        assert!(
            got.contains(k.as_str()),
            "{}: redact({:?}) = {got:?}; lost {k:?}",
            c.name,
            c.input
        );
    }
    assert!(
        got.contains(MARKER) && count >= 1,
        "{}: redact({:?}) = ({got:?}, {count}); want a marker",
        c.name,
        c.input
    );
}

fn check_unchanged(inputs: &[&str]) {
    for input in inputs {
        assert_eq!(redact(input), (input.to_string(), 0), "{input:?}");
    }
}

#[test]
fn audit_forms_are_masked() {
    let t = AUDIT_TAIL;
    let cases = vec![
        case("dotted password", "+spring.datasource.password=hunter2hunter2", &["hunter2hunter2"], &["spring.datasource.password="]),
        case("dotted secret key", "+app.secret.key=abcdef123456", &["abcdef123456"], &["app.secret.key="]),
        case("helm set", "+helm upgrade --set db.password=hunter2hunter2", &["hunter2hunter2"], &["db.password="]),
        case("mvn -D", "mvn -Dspring.datasource.password=hunter2hunter2 test", &["hunter2hunter2"], &["-Dspring.datasource.password="]),
        case("xml element", "+<password>hunter2hunter2</password>", &["hunter2hunter2"], &["<password>", "</password>"]),
        case("dockerfile env", "+ENV DB_PASS hunter2hunter2", &["hunter2hunter2"], &["ENV DB_PASS"]),
        case("xml attribute", r#"+<add key="ApiKey" value="abc123def456" />"#, &["abc123def456"], &[r#"key="ApiKey""#, "value="]),
        case("empty user url", "+REDIS_URL=redis://:hunter2hunter2@cache:6379/0", &["hunter2hunter2"], &["redis://", "cache:6379/0"]),
        case("slash in password", "+postgres://admin:ab/cd+ef@db/app", &["ab/cd+ef", "cd+ef"], &["postgres://", "db/app"]),
        case("at in password", "+postgres://admin:S3cr3tP@ss@db/app", &["S3cr3tP", "ss@"], &["db/app"]),
        case("curl -u", "+curl -u admin:hunter2hunter2 https://x", &["hunter2hunter2"], &["curl -u", "https://x"]),
        case("curl --user", "curl --user admin:hunter2hunter2 https://x", &["hunter2hunter2"], &["https://x"]),
        case("docker login -p", "docker login -u admin -p hunter2hunter2 registry.test", &["hunter2hunter2"], &["registry.test"]),
        case("docker login --password", "docker login --password hunter2hunter2 -u admin", &["hunter2hunter2"], &["-u admin"]),
        case("glft", format!("+x glft-{t}"), &[t], &[]),
        case("glcbt", format!("+x glcbt-64_{t}"), &[t], &[]),
        case("glimt", format!("+x glimt-{t}"), &[t], &[]),
        case("glsoat", format!("+x glsoat-{t}"), &[t], &[]),
        case("glffct", format!("+x glffct-{t}"), &[t], &[]),
        case("glagent", format!("+x glagent-{t}"), &[t], &[]),
        case("runner id", format!("+x GR1348941{t}"), &[t], &[]),
        case(
            "pgp block",
            format!("+{}\n+lQVYBGRxyzAAEADcQ1w8zYkP\n+9fX2mNb7LpQwErTyUiOpAsDf\n+=AbCd\n+{}", pgp_begin(), pgp_end()),
            &["lQVYBGRxyzAAEADcQ1w8zYkP", "9fX2mNb7LpQwErTyUiOpAsDf", "=AbCd"],
            &[],
        ),
        case(
            "cut ssh block",
            format!("x\n{}\nb3BlbnNzaC1rZXktdjEAAAAABG5vbmU\nQyNTUxOQAAACBabcdefghijklmnop\n", ssh_begin()),
            &["b3BlbnNzaC1rZXktdjEAAAAABG5vbmU", "QyNTUxOQAAACBabcdefghijklmnop"],
            &[],
        ),
        case(
            "key in a variable",
            format!("SSH_PRIVATE_KEY={}\nb3BlbnNzaC1rZXktdjEAAAAABG5vbmU\nshortlast\n-----END OPENSSH PRIVATE KEY-----\nnext", ssh_begin()),
            &["b3BlbnNzaC1rZXktdjEAAAAABG5vbmU", "shortlast"],
            &["next"],
        ),
        case(
            "cut key keeps the log after it",
            format!("{}\nb3BlbnNzaC1rZXktdjEAAAAABG5vbmU\nthe real failure happened\nexit code 1", ssh_begin()),
            &["b3BlbnNzaC1rZXktdjEAAAAABG5vbmU"],
            &["the real failure happened", "exit code 1"],
        ),
    ];
    for c in &cases {
        check_masked(c);
    }
    check_unchanged(&[
        "+spring.datasource.url=jdbc:postgresql://db/app",
        "+app.name=glabby",
        "+<name>glabby</name>",
        "+ENV PATH /usr/local/bin",
        "+ENV LANG en_US.UTF-8",
        r#"+<add key="Timeout" value="30" />"#,
        "+curl -u admin https://x",
        "+https://example.test/a@b/c",
        "+ssh://git@github.com/x/y.git",
        "+c.Token = tok",
        "+<keyring>file</keyring>",
        "+docker run -u 1000:1000 img",
        "+https://example.test:8080/users/me@x",
        "+self.token: str",
        "+std::map<Key> m < n;",
        "docker login registry.test",
        "docker login -p",
        "npm run build -p 3000",
    ]);
}

#[test]
fn audit_round_two_and_three_forms() {
    let ssh_block = format!(
        "\"{}\\n\" +\n\"MIIEvAIBADANBgkqhkiG9w0BAQEF\\n\" +\n\"QyNTUxOQAAACBzZXR1cA\\n\" +\n\"-----END PRIVATE{}\"",
        "-----BEGIN PRIVATE KEY-----", " KEY-----"
    );
    let cases = vec![
        case(
            "json dotted key",
            r#"{"spring.datasource.password": "hunter2hunter2"}"#,
            &["hunter2hunter2"],
            &[r#""spring.datasource.password""#],
        ),
        case(
            "single quoted dotted key",
            "'db.password': 'hunter2'",
            &["hunter2"],
            &["'db.password'"],
        ),
        case(
            "quoted dotted key spaced equals",
            r#""db.password" = "hunter2""#,
            &["hunter2"],
            &[r#""db.password""#],
        ),
        case(
            "quoted aws key",
            r#""aws.secret_key": "AKIAabc""#,
            &["AKIAabc"],
            &[],
        ),
        case(
            "quoted auth token",
            r#"{"auth.token": "abc123"}"#,
            &["abc123"],
            &[],
        ),
        case(
            "removed env line",
            "-ENV DB_PASS hunter2",
            &["hunter2"],
            &["ENV DB_PASS"],
        ),
        case(
            "xml single quotes",
            "<add key='ApiKey' value='abc123' />",
            &["abc123"],
            &["ApiKey"],
        ),
        case(
            "xml upper case attrs",
            r#"<add Key="ApiKey" Value="abc123def" />"#,
            &["abc123def"],
            &["ApiKey"],
        ),
        case(
            "xml value first",
            r#"<add value="abc123def" key="ApiKey"/>"#,
            &["abc123def"],
            &["ApiKey"],
        ),
        case(
            "xml value on next line",
            "<add key=\"ApiKey\"\n     value=\"abc123def\" />",
            &["abc123def"],
            &["ApiKey"],
        ),
        case(
            "plist same line",
            "<key>API_TOKEN</key><string>abc123xyz</string>",
            &["abc123xyz"],
            &["<key>API_TOKEN</key>"],
        ),
        case(
            "plist next line",
            "<key>API_TOKEN</key>\n\t<string>abc123xyz</string>",
            &["abc123xyz"],
            &["<key>API_TOKEN</key>"],
        ),
        case(
            "dotted spaced equals",
            "+db.password = hunter2hunter2",
            &["hunter2hunter2"],
            &["db.password"],
        ),
        case(
            "dotted one dot with digit",
            "db.password = abc123",
            &["abc123"],
            &["db.password"],
        ),
        case(
            "dotted two dots digit",
            "a.db.password = hunter2",
            &["hunter2"],
            &["a.db.password"],
        ),
        case(
            "dotted colon",
            "  spring.datasource.password: hunter2hunter2",
            &["hunter2hunter2"],
            &["spring.datasource.password"],
        ),
        case(
            "dotted auth token",
            "auth.token=abc123xyz",
            &["abc123xyz"],
            &["auth.token="],
        ),
        case(
            "curl glued user",
            "curl -uadmin:pw1234 https://x",
            &["pw1234"],
            &["-uadmin:"],
        ),
        case(
            "url extra at",
            "https://user:ab/cd@ef@host/x",
            &["ab/cd", "ef"],
            &["host/x"],
        ),
        case(
            "escaped comma",
            r"helm install --set auth.password=a\,b",
            &[r"a\,b", ",b"],
            &["auth.password="],
        ),
        case(
            "k8s env pair",
            "- name: DB_PASSWORD\n  value: hunter2hunter2",
            &["hunter2hunter2"],
            &["name: DB_PASSWORD", "value:"],
        ),
        case(
            "k8s env pair quoted",
            "  - name: API_TOKEN\n    value: \"abc123xyz\"",
            &["abc123xyz"],
            &["API_TOKEN"],
        ),
        case(
            "ecs pair",
            r#"{"name": "DB_PASSWORD", "value": "hunter2hunter2"}"#,
            &["hunter2hunter2"],
            &[r#""DB_PASSWORD""#],
        ),
        case(
            "json key and value",
            r#"{"key":"API_TOKEN","value":"hunter2hunter2"}"#,
            &["hunter2hunter2"],
            &[],
        ),
        case(
            "block literal",
            "password: |\n  line1secret\n  line2secret\nnext: x",
            &["line1secret", "line2secret"],
            &["password: |", "next: x"],
        ),
        case(
            "block folded",
            "db:\n  password: >-\n    abc123def\n  host: x",
            &["abc123def"],
            &[">-", "host: x"],
        ),
        case(
            "pair diff both values",
            "   - name: DB_PASSWORD\n-    value: oldsecret1\n+    value: newsecret2",
            &["oldsecret1", "newsecret2"],
            &["DB_PASSWORD", "value:"],
        ),
        case(
            "pair diff added both",
            "+  - name: DB_PASSWORD\n+    value: newsecret2",
            &["newsecret2"],
            &["DB_PASSWORD"],
        ),
        case(
            "pair upper case keys",
            "Environment:\n  - Name: DB_PASSWORD\n    Value: hunter2hunter2",
            &["hunter2hunter2"],
            &["DB_PASSWORD", "Value:"],
        ),
        case(
            "pair json upper",
            r#"{"Name": "DB_PASSWORD", "Value": "hunter2hunter2"}"#,
            &["hunter2hunter2"],
            &[r#""DB_PASSWORD""#],
        ),
        case(
            "pair go struct",
            r#"corev1.EnvVar{Name: "DB_PASSWORD", Value: "hunter2hunter2"}"#,
            &["hunter2hunter2"],
            &[r#""DB_PASSWORD""#],
        ),
        case(
            "pair terraform env",
            "env {\n  name  = \"DB_PASSWORD\"\n  value = \"hunter2hunter2\"\n}",
            &["hunter2hunter2"],
            &[r#""DB_PASSWORD""#],
        ),
        case(
            "pair helm set",
            "set {\n  name  = \"auth.password\"\n  value = \"hunter2hunter2\"\n}",
            &["hunter2hunter2"],
            &[r#""auth.password""#],
        ),
        case(
            "pair terraform crlf",
            "env {\r\n  name  = \"DB_PASSWORD\"\r\n  value = \"hunter2hunter2\"\r\n}",
            &["hunter2hunter2"],
            &[r#""DB_PASSWORD""#],
        ),
        case(
            "plist diff marker",
            "+\t<key>API_TOKEN</key>\n+\t<string>hunter2hunter2</string>",
            &["hunter2hunter2"],
            &["<key>API_TOKEN</key>"],
        ),
        case(
            "plist removed marker crlf",
            "-\t<key>API_TOKEN</key>\r\n-\t<string>hunter2hunter2</string>",
            &["hunter2hunter2"],
            &["<key>API_TOKEN</key>"],
        ),
        case(
            "plist context marker",
            " \t<key>API_TOKEN</key>\n \t<string>hunter2hunter2</string>",
            &["hunter2hunter2"],
            &["<key>API_TOKEN</key>"],
        ),
        case(
            "xml tag diff marker",
            "+<add key=\"ApiKey\"\n+     value=\"hunter2hunter2\" />",
            &["hunter2hunter2"],
            &["ApiKey"],
        ),
        case(
            "xml tag removed marker",
            "-<add key=\"ApiKey\"\n-     value=\"hunter2hunter2\" />",
            &["hunter2hunter2"],
            &["ApiKey"],
        ),
        case(
            "xml tag bare attribute",
            r#"<input required name="api_key" value="abc123">"#,
            &["abc123"],
            &["api_key", "required"],
        ),
        case(
            "env buildkit gutter",
            "   3 |     ENV DB_PASS hunter2hunter2",
            &["hunter2hunter2"],
            &["DB_PASS"],
        ),
        case(
            "env legacy step",
            "Step 3/7 : ENV DB_PASS hunter2hunter2",
            &["hunter2hunter2"],
            &["DB_PASS"],
        ),
        case(
            "env buildkit stage",
            " > [build 3/7] ENV DB_PASS hunter2hunter2",
            &["hunter2hunter2"],
            &["DB_PASS"],
        ),
        case(
            "env legacy step lower",
            "Step 3/7 : env DB_PASS hunter2hunter2",
            &["hunter2hunter2"],
            &["DB_PASS"],
        ),
        case(
            "env buildkit plain",
            "#5 [3/7] ENV DB_PASS hunter2hunter2",
            &["hunter2hunter2"],
            &["DB_PASS"],
        ),
        case(
            "env removed tab",
            "-ENV\tDB_PASS hunter2hunter2",
            &["hunter2hunter2"],
            &["DB_PASS"],
        ),
        case(
            "pair crlf values",
            "- name: DB_PASSWORD\r\n  value: hunter2hunter2\r\nnext: x",
            &["hunter2hunter2"],
            &["[masked]\r\nnext: x"],
        ),
        case(
            "env buildkit arrows",
            ">>> ENV DB_PASS hunter2hunter2",
            &["hunter2hunter2"],
            &["DB_PASS"],
        ),
        case(
            "env added upper",
            "+ENV DB_PASS hunter2hunter2",
            &["hunter2hunter2"],
            &["DB_PASS"],
        ),
        case(
            "block scalar diff",
            " db:\n+  password: |\n+    secretline\n   host: x\n   port: 5432",
            &["secretline"],
            &["host: x", "port: 5432"],
        ),
        case(
            "block scalar diff root",
            "+password: |\n+  s3cretline\n context: a\n context2: b\n+added",
            &["s3cretline"],
            &["context: a", "context2: b", "+added"],
        ),
        case(
            "block scalar comment",
            "password: | # c\n  secretbody",
            &["secretbody"],
            &["password: | # c"],
        ),
        case(
            "block scalar tag",
            "password: !!binary |\n  aHVudGVyMmh1bnRlcjI=",
            &["aHVudGVyMmh1bnRlcjI="],
            &["!!binary"],
        ),
        case(
            "block scalar crlf",
            "password: |\r\n  secretbody\r\nnext: x",
            &["secretbody"],
            &["[masked]\r\nnext: x"],
        ),
        case(
            "block scalar indicator comment",
            "password: |2- # c\n    secretbody",
            &["secretbody"],
            &["password: |2- # c"],
        ),
        case(
            "go concat key",
            ssh_block,
            &["MIIEvAIBADANBgkqhkiG9w0BAQEF", "QyNTUxOQAAACBzZXR1cA"],
            &[],
        ),
    ];
    for c in &cases {
        check_masked(c);
    }
    check_unchanged(&[
        "+spring.session.timeout=30m",
        "server.servlet.session.cookie.name=JSESSIONID",
        "jwt.expiration=3600",
        "token.ttl=60",
        "+c.Token = tok",
        "+self.token: str",
        "+this.token = token()",
        "<key>CFBundleIdentifier</key>\n<string>com.example.app</string>",
        "docker run -u 1000:1000 -e URL=http://x img",
        "sudo -u postgres:postgres psql # see https://x",
        "curl -u 1000:1000 https://x",
        "- name: LOG_LEVEL\n  value: debug",
        "curl -u admin:[MASKED] https://x",
        "ENV DB_PASS [MASKED]",
        "<password>[MASKED]</password>",
        "- name: DB_PASSWORD\n  value: [MASKED]",
        "t.token = tok",
        "r.auth = append(r.auth, h)",
        "\t\t{Name: \"SECRET_KEY\", Value: v.Value},",
        "- name: DB_PASSWORD\n  value: cfg.Value",
        "+\tc.cfg.token = tok",
        "+\tr.opts.password = password",
        "+\ts.client.token = token",
        "+\tc.http.token = t",
        "a.db.password = hunter",
        "- ENV API_KEY is required",
        "- env token must be set before deploy",
        "+ ENV API_KEY is required",
        "{\"name\": \"DB_PASSWORD\", \"valueFrom\": \"arn:aws:x\"},\n{\"name\": \"LOG_LEVEL\", \"value\": \"debug\"}",
        "env:\n- name: DB_PASSWORD\n- value: x",
        "<add key=\"token.ttl\" value=\"60\"/>",
        "<token.ttl>60</token.ttl>",
        "<key>token.ttl</key><string>60</string>",
        "https://gitlab-ci-token:[MASKED]@gitlab.com/g/p.git",
        "password: !!binary |\n  [MASKED]",
        "{Name: \"SECRET_KEY\", Value: v.Value},",
        "Step 3/7 : ENV LOG_LEVEL debug",
        "3 | env token must be set",
        "> [not a stage ENV DB_PASS x",
        "#5 [no stage ENV DB_PASS x",
        "+<key>CFBundleName</key>\n+<string>app</string>",
        "it's\nthe 'password\n'=hunter2",
    ]);
}

#[test]
fn text_masked_by_gitlab_is_not_counted_again() {
    for input in [
        "curl -u admin:[MASKED] https://x",
        "ENV DB_PASS [MASKED]",
        "<password>[MASKED]</password>",
    ] {
        assert_eq!(redact_with(input, "\0"), (input.to_string(), 0), "{input}");
    }
}

#[test]
fn an_escaped_separator_is_part_of_the_value() {
    assert_eq!(redact(r"PASSWORD=ab\,cd rest").0, "PASSWORD=[masked] rest");
}

#[test]
fn a_cut_key_keeps_an_error_line_and_its_exit_code() {
    let text = format!(
        "{}\nb3BlbnNzaC1rZXktdjEAAAAABG5vbmU\nERROR: Job failed: exit code 1",
        ssh_begin()
    );
    assert_eq!(
        redact(&text),
        ("[masked]\nERROR: Job failed: exit code 1".to_string(), 1)
    );
    let armored = format!(
        "{}\nComment: x\nVersion: 1\n\nlQVYBGRxyzAAEADc\nERROR: boom",
        pgp_begin()
    );
    assert_eq!(redact(&armored), ("[masked]\nERROR: boom".to_string(), 1));
}

#[test]
fn a_private_key_label_with_a_digit_is_not_a_header() {
    assert_eq!(redact("-----BEGIN PRIVATE KEY 1-----\nabc").1, 0);
}

#[test]
fn a_public_key_block_without_an_end_does_not_wipe_the_log() {
    let text = "-----BEGIN PUBLIC KEY-----\nERROR: boom\nexit code 1";
    assert_eq!(redact(text), (text.to_string(), 0));
}

#[test]
fn a_terminated_public_key_block_is_masked() {
    let text = format!(
        "a\n-----BEGIN PUBLIC{k}\nMFkwEwYHKoZIzj0C\n-----END PUBLIC{k}\nb",
        k = " KEY-----"
    );
    assert_eq!(redact(&text), ("a\n[masked]\nb".to_string(), 1));
}

/// Every scanner must stay linear on hostile input: 4x the text takes about
/// 4x, never 16x (a ratio, not an absolute time).
#[test]
fn audit_rules_are_linear() {
    use std::time::{Duration, Instant};
    let kib = 256 * 1024;
    let r = |s: &str, n: usize| s.repeat(n);
    let begin_pgp = format!("{}\n", pgp_begin());
    let begin_rsa = format!("-----BEGIN RSA PRIVATE{}", " KEY-----");
    let go_concat = format!("\"-----BEGIN PRIVATE{}\\n\" +\n", " KEY-----");
    let hostile: Vec<(&str, String)> = vec![
        ("equals", r("a.b.c=", kib / 6)),
        ("at signs", r("a@", kib / 2)),
        ("angle brackets", r("<", kib)),
        ("open tags", r("<password>x", kib / 11)),
        ("nested tags", r("<a><password>", kib / 13)),
        ("begin no end", r(&begin_pgp, kib / 40)),
        ("begin one line", r(&begin_rsa, kib / 32)),
        (
            "begin long label",
            format!("-----BEGIN {}1-----", r("PRIVATE KEY ", kib / 12)),
        ),
        ("scheme repeats", r("://", kib / 3)),
        ("scheme then at", r("a://x", kib / 5) + "@"),
        ("scheme colons", r("x://u:p", kib / 7) + "@h"),
        ("userinfo", format!("https://{}@h/", r("u:p", kib / 3))),
        (
            "userinfo slash",
            format!("https://u:{}@h/", r("p/", kib / 2)),
        ),
        ("dash u", r("curl -u a:b -u ", kib / 15)),
        ("dash p login", r("docker login -p a -p ", kib / 21)),
        ("env lines", r("ENV DB_PASS x\n", kib / 14)),
        ("key attrs", r("<add key=\"a\" ", kib / 13)),
        ("name esc", r("name:a\\,", kib / 8)),
        ("name esc eq", r("name = a\\;", kib / 10)),
        ("header anchor", r("password:&", kib / 10)),
        ("header tag", r("password:!a,", kib / 12)),
        ("header tag eq", r("token=!x;", kib / 9)),
        (
            "pairs tf next",
            format!("name = \"DB_PASSWORD\"\n{}", r("value=null;", kib / 11)),
        ),
        ("value esc", r("password:t.Token\\,", kib / 17)),
        (
            "pairs one line",
            r("{\"name\":\"DB_PASSWORD\",\"value\":null} ", kib / 36),
        ),
        (
            "pairs next",
            format!("- name: DB_PASSWORD\n{}", r("value: null, ", kib / 13)),
        ),
        (
            "pairs many",
            r("- name: DB_PASSWORD\n  value: null\n", kib / 34),
        ),
        ("block scalar", r("password: |\n  x\n", kib / 18)),
        ("block blanks", format!("password: |\n{}", r("\n", kib))),
        ("block bare", r("password: |\n", kib / 13)),
        ("plist", r("<key>API_TOKEN</key>\n", kib / 21)),
        ("tag quotes", r("<a x=\"", kib / 6)),
        (
            "tag long",
            r(&format!("<a key=\"k\" {}=\"", "z".repeat(100)), kib / 120),
        ),
        ("escapes", format!("a.password={}", r("a\\,", kib / 3))),
        ("go concat", r(&go_concat, kib / 32)),
        ("flags", format!("curl {}", r("-uaa:b ", kib / 7))),
        (
            "far at",
            format!("{}@{}", r("x://u:1/", kib / 16), r("h", kib / 2)),
        ),
        (
            "far at tail",
            format!("{}@{}", r("x://u:1/", kib / 16), r("h/@", kib / 6)),
        ),
        ("block header", r("password: |x ", kib / 13)),
        ("block header c", r("password: | # ", kib / 14)),
        ("block indic", r("password: |2-+ ", kib / 15)),
        (
            "pair diff",
            r("-  - name: DB_PASSWORD\n-    value: x\n", kib / 36),
        ),
        ("pair eq", r("name = \"DB_PASSWORD\" value = x\n", kib / 30)),
        ("plist diff", r("+<key>API_TOKEN</key>\n+", kib / 24)),
        ("tag diff", r("+<a key=\"k\"\n+", kib / 14)),
        ("tag bare", r("<a b c d key=\"k\" ", kib / 18)),
        ("env gutter", r("   3 | ENV A b\nStep 3/7 : ENV", kib / 26)),
        (
            "env gutter big",
            format!("{}| ENV DB_PASS x\n", " ".repeat(kib / 2)),
        ),
        (
            "block diff",
            format!("+password: |\n{}", r("+  s\n context: a\n", kib / 20)),
        ),
        ("dotted spaces", r("a.b.c = x ", kib / 10)),
        ("digest refs", r("a:b@sha256:0 ", kib / 13)),
        (
            "digest runs",
            r(&format!("sha256:{} ", "0a".repeat(32)), kib / 72),
        ),
        ("kube run", r("runner-1-project-", kib / 17)),
        ("fields", format!("curl {}", r("x/ ", kib / 3))),
        ("query marks", r("?a?b#c", kib / 6)),
        ("query quotes", r("?\"a?'", kib / 5)),
        ("flags spaced", r("--token --x ", kib / 12)),
        ("flag open quote", r("--token \"x ", kib / 11)),
        (
            "flag continuation",
            format!("--token {}", r("\\\n", kib / 2)),
        ),
        ("mysql flags", format!("mysql {}", r("-pa ", kib / 4))),
        ("sshpass", r("sshpass -p a ", kib / 13)),
        ("bearer", r("bearer ", kib / 7)),
        ("bearer spaces", format!("bearer{}x", r(" ", kib))),
        ("escaped names", r("\\\"token\\\":", kib / 10)),
        ("escaped open", r("\\\"token\\\":\\\"", kib / 13)),
        ("backslashes", r("\\", kib)),
        ("sig", r("&sig=a", kib / 6)),
        ("vendor", r("AIza-hf_-sk_live_-", kib / 18)),
        ("unclosed quote", r("PASSWORD=\"a ", kib / 12)),
        ("bearer quote", r("bearer \"", kib / 8)),
        ("bearer backslashes", format!("bearer {}", r("\\", kib))),
        ("escaped amp", r("\\u0026token=a", kib / 13)),
        ("escaped amp empty", r("\\u0026token=", kib / 12)),
        ("escaped amp sig", r("\\u0026sig=a", kib / 11)),
        ("bracket open", r("a[", kib / 2)),
        ("bracket run", format!("a{}", r("[b]", kib / 3))),
        ("bracket keys", r("a[token]=x;", kib / 11)),
        ("bracket spaced", r("a[token] = x\\;", kib / 14)),
        ("bracket quotes", format!("a[{}", r("\"", kib))),
        ("redis parens", format!("redis-cli {}", r("$( ", kib / 3))),
        (
            "redis parens glued",
            format!("redis-cli {}", r("$(", kib / 2)),
        ),
        (
            "redis quote pairs",
            format!("redis-cli {}", r("'\"", kib / 2)),
        ),
        (
            "redis odd quote",
            format!("redis-cli '{}", r("\"a", kib / 2)),
        ),
        (
            "redis quoted glued",
            format!("redis-cli {}", r("\"-ax ", kib / 6)),
        ),
        ("redis separators", r("x;redis-cli|", kib / 12)),
        (
            "vendor tail",
            format!("sk_test_{}", r("a_-sk_test_", kib / 11)),
        ),
        ("bearer concat", r("\"Bearer \"+x ", kib / 12)),
        ("numbered brackets", format!("a{}", r("[0]", kib / 3))),
        ("escaped amp query", r("?token=a\\u0026", kib / 14)),
        ("redis flags", format!("redis-cli {}", r("-a ", kib / 3))),
        ("redis glued", format!("redis-cli {}", r("-a\"x ", kib / 5))),
        ("redis words", r("redis-cli;", kib / 10)),
        ("redis path", format!("{}redis-cli -a x", r("/", kib))),
        ("new vendors", r("whsec_-hvs.-sk_test_-rk_test_-", kib / 30)),
    ];
    let fastest = |s: &str| {
        (0..3)
            .map(|_| {
                let t = Instant::now();
                redact(s);
                t.elapsed()
            })
            .min()
            .unwrap()
    };
    for (name, input) in &hostile {
        let mut quarter = input.len() / 4;
        while !input.is_char_boundary(quarter) {
            quarter -= 1;
        }
        let t1 = fastest(&input[..quarter]);
        let t4 = fastest(input);
        assert!(
            t4 <= t1 * 12 + Duration::from_millis(150),
            "{name}: 4x input took {t4:?} vs {t1:?}: not linear"
        );
    }
}
