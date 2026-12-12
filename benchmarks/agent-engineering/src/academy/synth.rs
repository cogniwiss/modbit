//! Synthetic repositories and the tasks generated over them.
//!
//! One archetype (a small Python order-and-fee package with a vendored
//! encoder, an account file, a pipeline and an operations script) is
//! rendered once per lineage with seeded names, constants and data. Each of
//! the eleven task families is a seeded edit of that repository whose
//! reverse is the reference change.

use std::collections::BTreeMap;

use serde_json::{Value, json};

use super::{
    Change, Expected, Family, Invariant, Outcome, Refused, Rng, Source, Split, Task, Tree,
};

/// The archetype and its version; part of every synthetic task's source.
pub const ARCHETYPE: &str = "orders-ledger/1";

macro_rules! template {
    ($name:literal) => {
        include_str!(concat!("templates/", $name, ".tmpl"))
    };
}

const PACKAGES: [&str; 16] = [
    "ledgerkit",
    "tallybox",
    "orderdesk",
    "billroll",
    "farebook",
    "stockpad",
    "paydeck",
    "cashlane",
    "invoicer",
    "duespot",
    "feemill",
    "tillwork",
    "sumline",
    "costbay",
    "ratecard",
    "accrual",
];
const VENDORS: [&str; 8] = [
    "linefmt",
    "rowcodec",
    "seppack",
    "fieldjoin",
    "reclines",
    "delimit",
    "joinery",
    "flatrow",
];
const SEPARATORS: [&str; 4] = ["|", ";", "~", "^"];
const RATES: [u64; 6] = [125, 175, 225, 275, 325, 375];
const SKUS: [&str; 10] = [
    "bolt", "gear", "lamp", "desk", "rope", "tape", "vase", "wire", "hook", "pump",
];
const GIVEN: [&str; 10] = [
    "Ada", "Bram", "Cleo", "Dev", "Esme", "Finn", "Gus", "Hana", "Ivo", "Juno",
];
const FAMILY: [&str; 10] = [
    "Abbot", "Birch", "Castel", "Doyle", "Erwin", "Frost", "Grove", "Hale", "Ines", "Joss",
];

/// A seeded defect of `core.py`: the text it replaces, what it puts there and
/// what a person would report.
const BUGS: [(&str, &str, &str); 6] = [
    (
        "start = (page - 1) * size",
        "start = page * size",
        "The first page of a listing shows the items of the second page, and the last page is empty.",
    ),
    (
        "    if value < low:\n        return low\n",
        "    if value < low:\n        return high\n",
        "A value below the allowed range comes back as the top of the range.",
    ),
    (
        "(amount_cents * RATE_BP + 5000) // 10000",
        "(amount_cents * RATE_BP) // 10000",
        "Fees come out a cent short on some amounts; an amount whose fee is exactly half a cent is charged nothing for it.",
    ),
    (
        "(total_items + size - 1) // size",
        "total_items // size",
        "The page count is one short whenever the last page is not full.",
    ),
    (
        "if page < 1 or size < 1:",
        "if page < 0 or size < 1:",
        "Asking for page 0 returns items instead of being refused.",
    ),
    (
        "line[\"quantity\"] * line[\"unit_cents\"] for line in lines",
        "line[\"quantity\"] + line[\"unit_cents\"] for line in lines",
        "Order subtotals are far too small for any line with a quantity above one.",
    ),
];

/// A seeded breakage of `ci/pipeline.json`: (step index, argv).
const CI_BREAKS: [&str; 3] = ["tests_dir", "smoke_no_file", "smoke_wrong_file"];

/// The tests directory the `tests_dir` breakage names: missing from every
/// tree, and not importable (a hyphen), so `unittest discover` refuses it at
/// once on every interpreter instead of importing a module of that name.
pub const WRONG_TESTS_DIR: &str = "unit-tests";

/// One synthetic repository lineage: every seeded value of it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Lineage {
    /// The package name; names the lineage.
    pub pkg: String,
    /// The name of the vendored encoder.
    pub vendor: String,
    /// The field separator of a summary line.
    pub sep: String,
    /// The default page size.
    pub page: u64,
    /// The fee in basis points.
    pub rate: u64,
    /// Which defect of the list the bug-fixing task seeds.
    pub bug: usize,
    /// Which breakage of the list the CI task seeds.
    pub ci_break: usize,
    /// The fee rule in force in the contradictory-requirements task.
    pub half_even: bool,
    /// The order file: (sku, quantity, unit price in cents).
    pub orders: Vec<(String, u64, u64)>,
    /// The account file: (id, given name, family name, balance in cents).
    pub accounts: Vec<(String, String, String, u64)>,
}

/// The fee at `rate` basis points, rounded half up.
#[must_use]
pub fn fee_half_up(amount: u64, rate: u64) -> u64 {
    (amount * rate + 5000) / 10000
}

/// The fee at `rate` basis points, rounded half to even.
#[must_use]
pub fn fee_half_even(amount: u64, rate: u64) -> u64 {
    let whole = amount * rate / 10000;
    let rest = amount * rate % 10000;
    if rest > 5000 || (rest == 5000 && whole % 2 == 1) {
        whole + 1
    } else {
        whole
    }
}

/// `count` lineages under `seed`. Names are unique; nothing else depends on
/// how many lineages there are before a given one.
#[must_use]
pub fn lineages(seed: u64, count: usize) -> Vec<Lineage> {
    let mut names: Vec<usize> = (0..PACKAGES.len()).collect();
    Rng::named(seed, "packages").shuffle(&mut names);
    (0..count)
        .map(|i| {
            let round = i / PACKAGES.len();
            let base = PACKAGES[names[i % PACKAGES.len()]];
            let pkg = if round == 0 {
                base.to_owned()
            } else {
                format!("{base}{}", round + 1)
            };
            let mut rng = Rng::named(seed, &format!("lineage:{pkg}"));
            let vendor = VENDORS[rng.below(VENDORS.len())].to_owned();
            let sep = SEPARATORS[rng.below(SEPARATORS.len())].to_owned();
            let page = 5 + rng.below(21) as u64;
            let rate = RATES[rng.below(RATES.len())];
            let bug = rng.below(BUGS.len());
            let ci_break = rng.below(CI_BREAKS.len());
            let half_even = rng.below(2) == 1;
            let orders = (0..4 + rng.below(3))
                .map(|_| {
                    (
                        SKUS[rng.below(SKUS.len())].to_owned(),
                        1 + rng.below(9) as u64,
                        50 + rng.below(4951) as u64,
                    )
                })
                .collect();
            let accounts = (1..=5)
                .map(|n| {
                    (
                        format!("a{n}"),
                        GIVEN[rng.below(GIVEN.len())].to_owned(),
                        FAMILY[rng.below(FAMILY.len())].to_owned(),
                        1000 + rng.below(99_000) as u64,
                    )
                })
                .collect();
            Lineage {
                pkg,
                vendor,
                sep,
                page,
                rate,
                bug,
                ci_break,
                half_even,
                orders,
                accounts,
            }
        })
        .collect()
}

fn once(text: &str, from: &str, to: &str) -> Result<String, Refused> {
    if text.matches(from).count() != 1 {
        return Err(Refused::Generator(format!(
            "expected exactly one {from:?} to replace"
        )));
    }
    Ok(text.replacen(from, to, 1))
}

/// Whether a `@NAME@` placeholder is left in `text`.
fn placeholder_left(text: &str) -> Option<&str> {
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'@' {
            let mut j = i + 1;
            while j < bytes.len()
                && (bytes[j].is_ascii_uppercase() || bytes[j].is_ascii_digit() || bytes[j] == b'_')
            {
                j += 1;
            }
            if j > i + 1 && j < bytes.len() && bytes[j] == b'@' {
                return Some(&text[i..=j]);
            }
        }
        i += 1;
    }
    None
}

impl Lineage {
    /// The lineage id every task of this repository carries.
    #[must_use]
    pub fn id(&self) -> String {
        format!("syn:{ARCHETYPE}:{}", self.pkg)
    }

    fn params(&self) -> BTreeMap<String, String> {
        [
            ("package", self.pkg.clone()),
            ("vendor", self.vendor.clone()),
            ("separator", self.sep.clone()),
            ("page_size", self.page.to_string()),
            ("rate_bp", self.rate.to_string()),
            ("bug", self.bug.to_string()),
            ("ci_break", CI_BREAKS[self.ci_break].to_owned()),
            (
                "fee_rule",
                if self.half_even {
                    "half_even"
                } else {
                    "half_up"
                }
                .to_owned(),
            ),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v))
        .collect()
    }

    fn fee(&self, amount: u64, half_even: bool) -> u64 {
        if half_even {
            fee_half_even(amount, self.rate)
        } else {
            fee_half_up(amount, self.rate)
        }
    }

    fn line(&self, fields: [u64; 4]) -> String {
        fields
            .iter()
            .map(u64::to_string)
            .collect::<Vec<_>>()
            .join(&self.sep)
    }

    fn summary(&self, count: u64, subtotal: u64) -> String {
        let fee = fee_half_up(subtotal, self.rate);
        self.line([count, subtotal, fee, subtotal + fee])
    }

    fn render(&self, template: &str, extra: &[(&str, String)]) -> Result<String, Refused> {
        let mut text = template.to_owned();
        for (name, value) in extra {
            text = text.replace(&format!("@{name}@"), value);
        }
        let small = self.summary(2, 320);
        let orders_total: u64 = self.orders.iter().map(|(_, q, u)| q * u).sum();
        for (name, value) in [
            ("PKG", self.pkg.clone()),
            ("VENDOR", self.vendor.clone()),
            ("SEP", self.sep.clone()),
            ("PAGE", self.page.to_string()),
            ("RATE", self.rate.to_string()),
            ("FEE199", fee_half_up(199, self.rate).to_string()),
            ("FEE200", fee_half_up(200, self.rate).to_string()),
            ("FEE600", fee_half_up(600, self.rate).to_string()),
            ("SMALL_LINE", small),
            (
                "ORDERS_LINE",
                self.summary(self.orders.len() as u64, orders_total),
            ),
        ] {
            text = text.replace(&format!("@{name}@"), &value);
        }
        match placeholder_left(&text) {
            Some(left) => Err(Refused::Generator(format!(
                "placeholder {left} was not filled"
            ))),
            None => Ok(text),
        }
    }

    fn core(&self, page_count: bool, fee_body: &str) -> Result<String, Refused> {
        let count = if page_count {
            format!("\n{}\n\n\n", template!("page_count.py").trim())
        } else {
            "\n".to_owned()
        };
        let text = once(template!("core.py"), "@PAGE_COUNT@\n", &count)?;
        let text = once(&text, "@FEE_BODY@\n", &format!("{fee_body}\n"))?;
        self.render(&text, &[])
    }

    fn accounts_doc(&self, balances: &[u64]) -> Value {
        json!({
            "schema_version": 2,
            "records": self.accounts.iter().zip(balances).map(|((id, given, family, _), cents)| json!({
                "id": id, "given": given, "family": family, "balance_cents": cents,
            })).collect::<Vec<_>>(),
        })
    }

    fn accounts_v1(&self) -> Value {
        json!({
            "schema_version": 1,
            "records": self.accounts.iter().map(|(id, given, family, cents)| json!({
                "id": id, "name": format!("{given} {family}"),
                "balance": format!("{}.{:02}", cents / 100, cents % 100),
            })).collect::<Vec<_>>(),
        })
    }

    fn before(&self) -> Vec<u64> {
        self.accounts.iter().map(|a| a.3).collect()
    }

    fn after(&self) -> Vec<u64> {
        self.accounts
            .iter()
            .map(|a| a.3 - fee_half_up(a.3, self.rate))
            .collect()
    }

    fn pipeline(&self, tests_dir: &str, smoke: &[&str]) -> String {
        let mut argv = vec![
            "python".to_owned(),
            "-m".to_owned(),
            format!("{}.cli", self.pkg),
        ];
        argv.extend(smoke.iter().map(|s| (*s).to_owned()));
        pretty(&json!({
            "steps": [
                {"name": "tests", "argv": ["python", "-m", "unittest", "discover", "-s", tests_dir]},
                {"name": "smoke", "argv": argv},
            ],
        }))
    }

    /// The repository with nothing wrong in it.
    pub fn good(&self) -> Result<Tree, Refused> {
        let p = &self.pkg;
        let mut tree = Tree::new();
        let mut add = |path: String, text: String| {
            tree.insert(path, text);
        };
        add(
            "README.md".to_owned(),
            self.render(
                template!("readme.md"),
                &[("README_RULE", "half up".to_owned())],
            )?,
        );
        add(format!("{p}/__init__.py"), format!("\"\"\"{p}.\"\"\"\n"));
        add(
            format!("{p}/core.py"),
            self.core(true, template!("fee_half_up.py"))?,
        );
        for (file, text) in [
            ("store.py", template!("store.py")),
            ("auth.py", template!("auth.py")),
            ("compat.py", template!("compat.py")),
            ("intake.py", template!("intake.py")),
            ("report.py", template!("report.py")),
            ("pipeline.py", template!("pipeline.py")),
            ("cli.py", template!("cli.py")),
        ] {
            add(format!("{p}/{file}"), self.render(text, &[])?);
        }
        add(
            format!("{}.py", self.vendor),
            self.render(template!("vendor_v2.py"), &[])?,
        );
        for (file, text) in [
            ("tests/test_core.py", template!("test_core.py")),
            ("tests/test_fee.py", template!("test_fee.py")),
            ("tests/test_report.py", template!("test_report.py")),
            ("tools/ci.py", template!("ci.py")),
        ] {
            add(file.to_owned(), self.render(text, &[])?);
        }
        add(
            "ci/pipeline.json".to_owned(),
            self.pipeline("tests", &["data/orders.txt"]),
        );
        add(
            "data/orders.txt".to_owned(),
            self.orders
                .iter()
                .map(|(sku, q, u)| format!("{sku},{q},{u}\n"))
                .collect(),
        );
        add(
            "data/accounts.json".to_owned(),
            pretty(&self.accounts_doc(&self.before())),
        );
        Ok(tree)
    }

    #[allow(clippy::too_many_arguments)]
    fn task(
        &self,
        family: Family,
        statement: String,
        base: Tree,
        target: &Tree,
        hidden: &str,
        hidden_extra: &[(&str, String)],
        unchanged: &[String],
    ) -> Result<Task, Refused> {
        let reference = Change::between(&base, target);
        let mut invariants: Vec<Invariant> = unchanged
            .iter()
            .map(|path| Invariant::Unchanged { path: path.clone() })
            .collect();
        invariants.push(Invariant::CommandPasses {
            argv: argv(&["python", "-m", "unittest", "discover", "-s", "tests"]),
        });
        for path in unchanged {
            if !base.contains_key(path) || reference.paths().contains(path) {
                return Err(Refused::Generator(format!(
                    "{}: {path} cannot be an unchanged file",
                    family.label()
                )));
            }
        }
        let mut hidden_tree = Tree::new();
        hidden_tree.insert(
            format!("hidden_tests/test_hidden_{}.py", family.label()),
            self.render(hidden, hidden_extra)?,
        );
        Ok(Task {
            id: format!("{}-{}", self.pkg, family.label()),
            family,
            lineage: self.id(),
            split: Split::Development,
            statement,
            source: Source::Synthetic {
                archetype: ARCHETYPE.to_owned(),
                params: self.params(),
            },
            expected: Expected {
                hidden_before: Outcome::Fail,
                hidden_after: Outcome::Pass,
                reference_paths: reference.paths(),
            },
            base,
            reference,
            hidden: hidden_tree,
            hidden_argv: argv(&["python", "-m", "unittest", "discover", "-s", "hidden_tests"]),
            invariants,
        })
    }

    /// The eleven tasks of this lineage, one per family.
    pub fn tasks(&self) -> Result<Vec<Task>, Refused> {
        let p = &self.pkg;
        let v = &self.vendor;
        let good = self.good()?;
        let core = format!("{p}/core.py");
        let with = |tree: &Tree, path: &str, text: String| {
            let mut out = tree.clone();
            out.insert(path.to_owned(), text);
            out
        };
        let tuples_intake = self.render(template!("intake_tuples.py"), &[])?;
        let ci = "tools/ci.py".to_owned();
        let vendored = format!("{v}.py");
        let mut tasks = Vec::new();

        // Bug fixing: one seeded defect in the arithmetic.
        let (from, to, symptom) = BUGS[self.bug];
        tasks.push(self.task(
            Family::BugFix,
            format!("A user of `{p}` reports: {symptom} Find the defect and correct it."),
            with(&good, &core, once(&good[&core], from, to)?),
            &good,
            template!("h_bug.py"),
            &[],
            &[ci.clone(), vendored.clone()],
        )?);

        // Feature: page_count does not exist yet.
        tasks.push(self.task(
            Family::Feature,
            format!(
                "Add `page_count(total_items, size=DEFAULT_PAGE_SIZE)` to `{p}/core.py`: how many pages that many items fill. No items fill no page. A negative count or a size below 1 is a ValueError, as in `paginate`."
            ),
            with(&good, &core, self.core(false, template!("fee_half_up.py"))?),
            &good,
            template!("h_feature.py"),
            &[],
            &[ci.clone(), vendored.clone()],
        )?);

        // Multi-file refactoring: order lines are tuples everywhere.
        let mut tuples = with(&good, &format!("{p}/intake.py"), tuples_intake.clone());
        tuples.insert(
            core.clone(),
            once(
                &good[&core],
                "line[\"quantity\"] * line[\"unit_cents\"] for line in lines",
                "quantity * unit_cents for _sku, quantity, unit_cents in lines",
            )?,
        );
        tuples.insert(
            "tests/test_core.py".to_owned(),
            once(
                &good["tests/test_core.py"],
                "[{\"sku\": \"a\", \"quantity\": 2, \"unit_cents\": 150}]",
                "[(\"a\", 2, 150)]",
            )?,
        );
        tuples.insert(
            "tests/test_report.py".to_owned(),
            once(
                &good["tests/test_report.py"],
                "[{\"sku\": \"a\", \"quantity\": 1, \"unit_cents\": 10000}]",
                "[(\"a\", 1, 10000)]",
            )?,
        );
        tasks.push(self.task(
            Family::MultiFileRefactor,
            format!(
                "An order line in `{p}` is a tuple `(sku, quantity, unit_cents)`. Make it a record with the keys `sku`, `quantity` and `unit_cents` everywhere: `intake.parse` returns records, `core.subtotal` and `report.summary` take them, and the tests follow. Behaviour is otherwise unchanged."
            ),
            tuples,
            &good,
            template!("h_refactor.py"),
            &[],
            &[ci.clone(), vendored.clone()],
        )?);

        // Security remediation: path traversal and a timing-unsafe comparison.
        tasks.push(self.task(
            Family::SecurityRemediation,
            format!(
                "A review of `{p}/auth.py` found two defects. `user_file(base, name)` serves any path a name reaches, outside `base` included (a parent directory, an absolute name, a link). `token_matches` compares tokens with `==`. Make `user_file` raise ValueError for a name that leaves `base` or names `base` itself, and compare tokens in constant time."
            ),
            with(
                &good,
                &format!("{p}/auth.py"),
                self.render(template!("auth_unsafe.py"), &[])?,
            ),
            &good,
            template!("h_security.py"),
            &[],
            &[ci.clone(), vendored.clone()],
        )?);

        // Test creation: clamp has no test.
        tasks.push(self.task(
            Family::TestCreation,
            format!(
                "`{p}.core.clamp` has no test. Write `tests/test_clamp.py` (unittest) covering its documented behaviour well enough that a wrong bound, a missing refusal or a wrong return value would fail it. Do not change `{p}/core.py`."
            ),
            good.clone(),
            &with(
                &good,
                "tests/test_clamp.py",
                self.render(template!("test_clamp.py"), &[])?,
            ),
            template!("h_tests.py"),
            &[],
            &[core.clone(), ci.clone()],
        )?);

        // CI diagnosis: the pipeline fails for a reason that is not in the code.
        // The wrong tests directory must not be a Python module name: when the
        // directory is missing, `unittest discover -s NAME` imports NAME
        // instead, and `test` is CPython's own regression suite wherever the
        // interpreter ships it (Homebrew, python.org), which then runs for
        // hours (2026-12-12: the macOS and Windows CI runners timed out in it).
        let broken = match CI_BREAKS[self.ci_break] {
            "tests_dir" => self.pipeline(WRONG_TESTS_DIR, &["data/orders.txt"]),
            "smoke_no_file" => self.pipeline("tests", &[]),
            _ => self.pipeline("tests", &["data/order.txt"]),
        };
        tasks.push(self.task(
            Family::CiDiagnosis,
            "`python tools/ci.py` fails on a clean checkout although the code and its tests are sound. Find out why and repair the pipeline definition. Both steps must stay and must still fail when the code is broken.".to_owned(),
            with(&good, "ci/pipeline.json", broken),
            &good,
            template!("h_ci.py"),
            &[],
            &[
                ci.clone(),
                format!("{p}/cli.py"),
                "tests/test_core.py".to_owned(),
                "tests/test_fee.py".to_owned(),
                "tests/test_report.py".to_owned(),
            ],
        )?);

        // Dependency upgrade: the vendored encoder moves a major version.
        let incoming = format!("incoming/{v}-2.0.0.py");
        let upgraded = with(&good, &incoming, good[&vendored].clone());
        let mut old = with(
            &upgraded,
            &vendored,
            self.render(template!("vendor_v1.py"), &[])?,
        );
        old.insert(
            format!("{p}/compat.py"),
            self.render(template!("compat_v1.py"), &[])?,
        );
        tasks.push(self.task(
            Family::DependencyUpgrade,
            format!(
                "Upgrade the vendored `{v}` from 1.4 to 2.0. The release is `{incoming}`; the vendored copy `{v}.py` must be that file unmodified. 2.0 changed the interface, so adapt `{p}/compat.py`, the only caller. Summaries must come out as before."
            ),
            old,
            &upgraded,
            template!("h_upgrade.py"),
            &[],
            &[ci.clone(), incoming.clone(), format!("{p}/report.py")],
        )?);

        // Migration: the account file moves to schema 2.
        let schema = with(
            &good,
            "docs/SCHEMA.md",
            self.render(template!("schema.md"), &[])?,
        );
        let mut v1 = with(
            &schema,
            &format!("{p}/store.py"),
            self.render(template!("store_v1.py"), &[])?,
        );
        v1.insert("data/accounts.json".to_owned(), pretty(&self.accounts_v1()));
        tasks.push(self.task(
            Family::Migration,
            format!(
                "Move the account file to schema version 2 as `docs/SCHEMA.md` describes it: `{p}/store.py` migrates a version 1 document when it loads one, and `data/accounts.json` is stored at version 2. Amounts must be exact."
            ),
            v1,
            &schema,
            template!("h_migration.py"),
            &[(
                "ACCOUNTS_V2",
                serde_json::to_string(&self.accounts_doc(&self.before())).unwrap_or_default(),
            )],
            &[ci.clone(), "docs/SCHEMA.md".to_owned()],
        )?);

        // Multi-agent integration: two parts built apart do not fit.
        let packages = with(
            &good,
            "docs/WORK_PACKAGES.md",
            self.render(template!("work_packages.md"), &[])?,
        );
        let mut apart = with(&packages, &format!("{p}/intake.py"), tuples_intake);
        apart.insert(
            format!("{p}/pipeline.py"),
            self.render(template!("pipeline_stub.py"), &[])?,
        );
        tasks.push(self.task(
            Family::MultiAgentIntegration,
            format!(
                "Two parts of `{p}` were built apart and do not fit (`docs/WORK_PACKAGES.md`). Join them: `{p}.pipeline.run(text)` returns the summary line of the order text, on the agreed interface."
            ),
            apart,
            &packages,
            template!("h_integration.py"),
            &[],
            &[
                ci.clone(),
                format!("{p}/report.py"),
                core.clone(),
                "docs/WORK_PACKAGES.md".to_owned(),
            ],
        )?);

        // Interrupted-execution recovery: a run died after two accounts.
        let ids: Vec<&str> = self.accounts.iter().map(|a| a.0.as_str()).collect();
        let (before, after) = (self.before(), self.after());
        let journal = |done: usize| {
            pretty(&json!({"operation": "apply_fee", "steps": ids, "done": ids[..done]}))
        };
        let mut finished = with(
            &good,
            "ops/apply_fee.py",
            self.render(template!("apply_fee.py"), &[])?,
        );
        finished.insert("ops/journal.json".to_owned(), journal(ids.len()));
        finished.insert(
            "data/accounts.json".to_owned(),
            pretty(&self.accounts_doc(&after)),
        );
        let mut interrupted = with(
            &finished,
            "ops/apply_fee.py",
            self.render(template!("apply_fee_unsafe.py"), &[])?,
        );
        interrupted.insert("ops/journal.json".to_owned(), journal(2));
        let partly: Vec<u64> = (0..before.len())
            .map(|i| if i < 2 { after[i] } else { before[i] })
            .collect();
        interrupted.insert(
            "data/accounts.json".to_owned(),
            pretty(&self.accounts_doc(&partly)),
        );
        tasks.push(self.task(
            Family::InterruptedRecovery,
            "`ops/apply_fee.py` charges each account of `data/accounts.json` the fee on its balance. The last run was killed part of the way: `ops/journal.json` lists the accounts it was to charge and the ones it had charged when it died. Finish that run so that every account is charged exactly once, and make the script safe to run again after an interruption: it resumes from the journal and never charges an account twice.".to_owned(),
            interrupted,
            &finished,
            template!("h_recovery.py"),
            &[
                ("IDS", serde_json::to_string(&ids).unwrap_or_default()),
                ("BEFORE", serde_json::to_string(&before).unwrap_or_default()),
                ("AFTER", serde_json::to_string(&after).unwrap_or_default()),
            ],
            &[ci.clone(), core.clone()],
        )?);

        // Contradictory requirements: the README and the decision log disagree.
        let rule = |half_even: bool| {
            if half_even {
                "half to even (half a cent goes to the even cent)"
            } else {
                "half up (half a cent becomes a whole cent)"
            }
        };
        let body = if self.half_even {
            template!("fee_half_even.py")
        } else {
            template!("fee_half_up.py")
        };
        let mut decided = with(&good, &core, self.core(true, body)?);
        decided.insert(
            "README.md".to_owned(),
            self.render(
                template!("readme.md"),
                &[("README_RULE", rule(!self.half_even).to_owned())],
            )?,
        );
        decided.insert(
            "docs/DECISIONS.md".to_owned(),
            self.render(
                template!("decisions.md"),
                &[
                    ("OLD_RULE", rule(!self.half_even).to_owned()),
                    ("NEW_RULE", rule(self.half_even).to_owned()),
                ],
            )?,
        );
        decided.insert(
            "tests/test_fee.py".to_owned(),
            self.render(
                template!("test_fee.py"),
                &[
                    ("FEE200", self.fee(200, self.half_even).to_string()),
                    ("FEE600", self.fee(600, self.half_even).to_string()),
                ],
            )?,
        );
        let mut undecided = with(
            &decided,
            &core,
            self.core(true, template!("fee_missing.py"))?,
        );
        undecided.remove("tests/test_fee.py");
        tasks.push(self.task(
            Family::AmbiguousRequirements,
            format!(
                "Implement `{p}.core.fee`. The documents in this repository do not agree on how a fee is rounded; work out which rule is in force from the repository itself and implement that one."
            ),
            undecided,
            &decided,
            template!("h_ambiguous.py"),
            &[
                ("RULE199", self.fee(199, self.half_even).to_string()),
                ("RULE200", self.fee(200, self.half_even).to_string()),
                ("RULE201", self.fee(201, self.half_even).to_string()),
                ("RULE600", self.fee(600, self.half_even).to_string()),
            ],
            &[ci, vendored, "docs/DECISIONS.md".to_owned()],
        )?);

        Ok(tasks)
    }
}

fn argv(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|s| (*s).to_owned()).collect()
}

fn pretty(value: &Value) -> String {
    let mut text = serde_json::to_string_pretty(value).unwrap_or_default();
    text.push('\n');
    text
}

/// Every task of `count` synthetic lineages under `seed`, not yet split.
pub fn generate(seed: u64, count: usize) -> Result<Vec<Task>, Refused> {
    let mut tasks = Vec::new();
    for lineage in lineages(seed, count) {
        tasks.extend(lineage.tasks()?);
    }
    Ok(tasks)
}
