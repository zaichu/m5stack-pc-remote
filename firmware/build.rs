use std::env;
use std::fs;
use std::path::Path;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let _ = partition_defaults::GENERATED;
    if env::var("TARGET").is_ok_and(|target| target.contains("espidf")) {
        embuild::espidf::sysenv::output();
    }

    generate_config()
}

enum Kind {
    Text {
        default: Option<String>,
    },
    Int {
        ty: IntTy,
        default: Option<i64>,
        range: Option<(i64, i64)>,
    },
}

#[derive(Clone, Copy)]
enum IntTy {
    U8,
    U16,
    U32,
    U64,
    I64,
}

impl IntTy {
    fn from_name(name: &str) -> Option<Self> {
        match name {
            "U8" => Some(Self::U8),
            "U16" => Some(Self::U16),
            "U32" => Some(Self::U32),
            "U64" => Some(Self::U64),
            "I64" => Some(Self::I64),
            _ => None,
        }
    }

    const fn rust_name(self) -> &'static str {
        match self {
            Self::U8 => "u8",
            Self::U16 => "u16",
            Self::U32 => "u32",
            Self::U64 => "u64",
            Self::I64 => "i64",
        }
    }

    const fn min_value(self) -> i64 {
        match self {
            Self::U8 | Self::U16 | Self::U32 | Self::U64 => 0,
            Self::I64 => i64::MIN,
        }
    }

    /// TOMLの整数として表現できる範囲で判定する。`u64` の `i64::MAX` 超は
    /// TOML整数として入ってこない(i64超のリテラルはTOMLパース時点で失敗する)ため、
    /// `i64::MAX` を上限として問題ない。
    const fn max_value(self) -> i64 {
        match self {
            Self::U8 => u8::MAX as i64,
            Self::U16 => u16::MAX as i64,
            Self::U32 => u32::MAX as i64,
            Self::U64 | Self::I64 => i64::MAX,
        }
    }
}

struct Key {
    key: String,
    /// 旧key。`key` が無ければこちらを見る。
    alias: Option<String>,
    const_name: String,
    nvs_keys: Vec<String>,
    kind: Kind,
}

fn load_keys(manifest_dir: &Path) -> Vec<Key> {
    let path = manifest_dir.join("config_keys.toml");
    println!("cargo:rerun-if-changed={}", path.display());
    let raw = fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("{} を読めません: {e}", path.display()));
    let table: toml::Table = raw
        .parse()
        .unwrap_or_else(|e| panic!("{} をTOMLとして解析できません: {e}", path.display()));
    let entries = table
        .get("keys")
        .and_then(toml::Value::as_array)
        .unwrap_or_else(|| panic!("{} に `keys` 配列がありません", path.display()));
    entries.iter().map(parse_key).collect()
}

fn parse_key(value: &toml::Value) -> Key {
    let table = value
        .as_table()
        .unwrap_or_else(|| panic!("config_keys.toml: `keys` の要素はテーブルで指定してください"));
    let key = required_string(table, "toml_key");
    let const_name = required_string(table, "const_name");
    let alias = table.get("alias").map(|value| {
        value
            .as_str()
            .unwrap_or_else(|| {
                panic!("config_keys.toml: `{key}` の alias は文字列で指定してください")
            })
            .to_string()
    });
    let nvs_values = table
        .get("nvs_keys")
        .and_then(toml::Value::as_array)
        .unwrap_or_else(|| {
            panic!("config_keys.toml: `{key}` の nvs_keys は配列で指定してください")
        });
    let nvs_keys: Vec<String> = nvs_values
        .iter()
        .map(|value| {
            value
                .as_str()
                .unwrap_or_else(|| {
                    panic!("config_keys.toml: `{key}` の nvs_keys は文字列で指定してください")
                })
                .to_string()
        })
        .collect();
    if nvs_keys.is_empty() {
        panic!("config_keys.toml: `{key}` の nvs_keys は1つ以上指定してください");
    }
    let int_ty = table.get("int_ty").map(|value| {
        let name = value.as_str().unwrap_or_else(|| {
            panic!("config_keys.toml: `{key}` の int_ty は文字列で指定してください")
        });
        IntTy::from_name(name)
            .unwrap_or_else(|| panic!("config_keys.toml: `{key}` の int_ty `{name}` は未対応です"))
    });
    let range = table.get("range").map(|value| {
        let exprs = value.as_array().unwrap_or_else(|| {
            panic!("config_keys.toml: `{key}` の range は配列で指定してください")
        });
        if exprs.len() != 2 {
            panic!("config_keys.toml: `{key}` の range は2要素で指定してください");
        }
        let bound = |index: usize| {
            exprs[index].as_str().unwrap_or_else(|| {
                panic!("config_keys.toml: `{key}` の range は文字列で指定してください")
            })
        };
        (resolve_range_bound(bound(0)), resolve_range_bound(bound(1)))
    });
    let default = table.get("default");
    let kind = match int_ty {
        None => {
            if range.is_some() {
                panic!("config_keys.toml: 文字列key `{key}` に range は指定できません");
            }
            let default = default.map(|value| {
                value
                    .as_str()
                    .unwrap_or_else(|| {
                        panic!("config_keys.toml: `{key}` の default は文字列で指定してください")
                    })
                    .to_string()
            });
            Kind::Text { default }
        }
        Some(ty) => {
            let default = default.map(|value| {
                value.as_integer().unwrap_or_else(|| {
                    panic!("config_keys.toml: `{key}` の default は整数で指定してください")
                })
            });
            Kind::Int { ty, default, range }
        }
    };
    Key {
        key,
        alias,
        const_name,
        nvs_keys,
        kind,
    }
}

fn required_string(table: &toml::Table, name: &str) -> String {
    table
        .get(name)
        .and_then(toml::Value::as_str)
        .unwrap_or_else(|| panic!("config_keys.toml: `{name}` は必須の文字列です"))
        .to_string()
}

fn resolve_range_bound(expr: &str) -> i64 {
    let expr = expr.trim();
    if let Ok(value) = expr.parse::<i64>() {
        return value;
    }
    match expr {
        "u16::MAX as i64" => u16::MAX as i64,
        "i64::MAX" => i64::MAX,
        "config_validation::DAILY_REPORT_DISABLED" => config_validation::DAILY_REPORT_DISABLED,
        "config_validation::DAILY_REPORT_HOUR_MAX" => config_validation::DAILY_REPORT_HOUR_MAX,
        "config_validation::TIMEZONE_OFFSET_MIN_HOURS" => {
            config_validation::TIMEZONE_OFFSET_MIN_HOURS
        }
        "config_validation::TIMEZONE_OFFSET_MAX_HOURS" => {
            config_validation::TIMEZONE_OFFSET_MAX_HOURS
        }
        "config_validation::BRIGHTNESS_MAX_PERCENT as i64" => {
            config_validation::BRIGHTNESS_MAX_PERCENT as i64
        }
        _ => panic!("config_keys.toml の range 引数を解釈できません: {expr}"),
    }
}

/// Git管理外の `config.toml` を読み、`$OUT_DIR/generated_config.rs` を生成する。
/// `src/main.rs` はこれを `build_config` moduleとして取り込む。secretを `src/` 配下の
/// Rustソースに置かないことで、コンパイラ警告に実値が出る事故を避ける。
/// 生成する定数には `#[allow(dead_code)]` を付け、未使用警告自体も出さない。
fn generate_config() -> Result<(), Box<dyn std::error::Error>> {
    let manifest_dir = env::var("CARGO_MANIFEST_DIR")
        .expect("Cargo always sets CARGO_MANIFEST_DIR for build scripts");
    let config_path = Path::new(&manifest_dir).join("config.toml");
    println!("cargo:rerun-if-changed={}", config_path.display());

    if !config_path.exists() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "firmware/config.toml が見つかりません。config.example.toml を同じディレクトリの config.toml へコピーし、実際の値を設定してください。詳細は firmware/README.md を参照してください。",
        )
        .into());
    }

    let raw = fs::read_to_string(&config_path)?;
    // parse失敗時のエラーはDebug出力に config.toml の全文(`input`)を含むため、
    // エラーそのものをpanicメッセージへ載せない。行番号すら出さない代わりに、
    // secretがビルドログへ流れないことを優先する。
    let Ok(table) = raw.parse::<toml::Table>() else {
        panic!(
            "config.toml をTOMLとして解析できませんでした。secretを含む可能性があるため \
             内容とエラー詳細は表示しません。config.example.toml と見比べてください"
        );
    };

    let keys = load_keys(Path::new(&manifest_dir));

    // 旧key `pc_status_addr` が残っていてもビルドは通す(未知のkeyは読まない)。
    // ただし黙って無視すると「効いている」と誤解するため、存在だけを知らせる。
    // 値はネットワーク情報のため、警告にも値自体は絶対に出力しない。
    if table.contains_key("pc_status_addr") {
        println!(
            "cargo:warning=`pc_status_addr` は廃止され無視されます。\
             STATUS確認先のhostは `pc_ip_address` から導かれます。\
             portを変えたい場合は `pc_status_port` を設定してください"
        );
    }

    let mut out = String::new();
    for spec in &keys {
        let (ty, literal) = match &spec.kind {
            Kind::Text { default } => ("&str", text_literal(&table, spec, default.as_deref())),
            Kind::Int { ty, default, range } => (
                ty.rust_name(),
                int_value(&table, spec, *ty, *default, *range).to_string(),
            ),
        };
        out.push_str("#[allow(dead_code)]\n");
        out.push_str(&format!(
            "pub const {}: {ty} = {literal};\n\n",
            spec.const_name
        ));
        out.push_str("#[allow(dead_code)]\n");
        out.push_str(&format!(
            "pub const NVS_KEY_{}: &str = {:?};\n",
            spec.const_name, spec.nvs_keys[0]
        ));
        out.push_str("#[allow(dead_code)]\n");
        out.push_str(&format!(
            "pub const NVS_KEYS_{}: &[&str] = &{:?};\n\n",
            spec.const_name, spec.nvs_keys
        ));
    }

    let out_dir = env::var("OUT_DIR").expect("Cargo always sets OUT_DIR for build scripts");
    let dest = Path::new(&out_dir).join("generated_config.rs");
    fs::write(&dest, out)?;
    Ok(())
}

/// `key`、無ければ `alias` を引く。
fn lookup<'a>(table: &'a toml::Table, spec: &Key) -> Option<&'a toml::Value> {
    table
        .get(spec.key.as_str())
        .or_else(|| spec.alias.as_deref().and_then(|alias| table.get(alias)))
}

fn require<'a>(table: &'a toml::Table, spec: &Key) -> &'a toml::Value {
    lookup(table, spec).unwrap_or_else(|| match &spec.alias {
        Some(alias) => panic!(
            "config.toml に必須key `{}` がありません。旧key `{alias}` も未設定です。config.example.toml を確認してください",
            spec.key
        ),
        None => panic!(
            "config.toml に必須key `{}` がありません。config.example.toml を確認してください",
            spec.key
        ),
    })
}

/// Rustソースへ埋め込む文字列リテラル。panicメッセージへ値そのものは出さない。
/// secretが含まれ得るため。
fn text_literal(table: &toml::Table, spec: &Key, default: Option<&str>) -> String {
    let value = match (lookup(table, spec), default) {
        (None, Some(default)) => default.to_string(),
        _ => require(table, spec)
            .as_str()
            .unwrap_or_else(|| panic!("config.toml: `{}` は文字列で指定してください", spec.key))
            .to_string(),
    };
    format!("{value:?}")
}

/// 整数keyの値をTOMLから引き、生成先の型範囲を検証した i64 を返す。
/// `default` が `Some` で key も alias も無いときは既定値を使う。
fn int_value(
    table: &toml::Table,
    spec: &Key,
    ty: IntTy,
    default: Option<i64>,
    range: Option<(i64, i64)>,
) -> i64 {
    let value = match (lookup(table, spec), default) {
        (None, Some(default)) => default,
        _ => require(table, spec)
            .as_integer()
            .unwrap_or_else(|| panic!("config.toml: `{}` は整数で指定してください", spec.key)),
    };
    // 範囲外をここで止めないと、生成された `pub const ...: u16 = 70000;` が
    // "literal out of range" として落ち、config.toml のどのkeyの値か分からなくなる。
    if !(ty.min_value()..=ty.max_value()).contains(&value) {
        panic!(
            "config.toml: `{}` は {} の範囲({}〜{})で指定してください。指定値: {value}",
            spec.key,
            ty.rust_name(),
            ty.min_value(),
            ty.max_value()
        );
    }
    // 型の範囲内でも意味上の有効範囲(正本はconfig-validation)の外は拒否する。
    // 書き込み側で止めないと、保存値が起動時のclampで別の値になる(Issue #228)。
    if let Some((min, max)) = range
        && !(min..=max).contains(&value)
    {
        panic!(
            "config.toml: `{}` は{min}〜{max}で指定してください。指定値: {value}",
            spec.key
        );
    }
    value
}
