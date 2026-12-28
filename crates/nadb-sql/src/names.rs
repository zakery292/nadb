//! What MySQL 8.0 tells of character sets, collations and locales, and the
//! columns of its SHOW statements that nadb answers with no row.

use crate::value::Value;

/// (name, description, bytes a character at most, its collations: the name
/// after the set's, id with * for the default, sort length with n for NO PAD).
const SETS: &[(&str, &str, u8, &str)] = &[
    ("armscii8", "ARMSCII-8 Armenian", 1, "_bin:64:1 _general_ci:32*:1"),
    ("ascii", "US ASCII", 1, "_bin:65:1 _general_ci:11*:1"),
    ("big5", "Big5 Traditional Chinese", 2, "_bin:84:1 _chinese_ci:1*:1"),
    ("binary", "Binary pseudo charset", 1, ":63*:1n"),
    ("cp1250", "Windows Central European", 1, "_bin:66:1 _croatian_ci:44:1 _czech_cs:34:2 _general_ci:26*:1 _polish_ci:99:1"),
    ("cp1251", "Windows Cyrillic", 1, "_bin:50:1 _bulgarian_ci:14:1 _general_ci:51*:1 _general_cs:52:1 _ukrainian_ci:23:1"),
    ("cp1256", "Windows Arabic", 1, "_bin:67:1 _general_ci:57*:1"),
    ("cp1257", "Windows Baltic", 1, "_bin:58:1 _general_ci:59*:1 _lithuanian_ci:29:1"),
    ("cp850", "DOS West European", 1, "_bin:80:1 _general_ci:4*:1"),
    ("cp852", "DOS Central European", 1, "_bin:81:1 _general_ci:40*:1"),
    ("cp866", "DOS Russian", 1, "_bin:68:1 _general_ci:36*:1"),
    ("cp932", "SJIS for Windows Japanese", 2, "_bin:96:1 _japanese_ci:95*:1"),
    ("dec8", "DEC West European", 1, "_bin:69:1 _swedish_ci:3*:1"),
    ("eucjpms", "UJIS for Windows Japanese", 3, "_bin:98:1 _japanese_ci:97*:1"),
    ("euckr", "EUC-KR Korean", 2, "_bin:85:1 _korean_ci:19*:1"),
    ("gb18030", "China National Standard GB18030", 4, "_bin:249:1 _chinese_ci:248*:2 _unicode_520_ci:250:8"),
    ("gb2312", "GB2312 Simplified Chinese", 2, "_bin:86:1 _chinese_ci:24*:1"),
    ("gbk", "GBK Simplified Chinese", 2, "_bin:87:1 _chinese_ci:28*:1"),
    ("geostd8", "GEOSTD8 Georgian", 1, "_bin:93:1 _general_ci:92*:1"),
    ("greek", "ISO 8859-7 Greek", 1, "_bin:70:1 _general_ci:25*:1"),
    ("hebrew", "ISO 8859-8 Hebrew", 1, "_bin:71:1 _general_ci:16*:1"),
    ("hp8", "HP West European", 1, "_bin:72:1 _english_ci:6*:1"),
    ("keybcs2", "DOS Kamenicky Czech-Slovak", 1, "_bin:73:1 _general_ci:37*:1"),
    ("koi8r", "KOI8-R Relcom Russian", 1, "_bin:74:1 _general_ci:7*:1"),
    ("koi8u", "KOI8-U Ukrainian", 1, "_bin:75:1 _general_ci:22*:1"),
    ("latin1", "cp1252 West European", 1, "_bin:47:1 _danish_ci:15:1 _general_ci:48:1 _general_cs:49:1 _german1_ci:5:1 _german2_ci:31:2 _spanish_ci:94:1 _swedish_ci:8*:1"),
    ("latin2", "ISO 8859-2 Central European", 1, "_bin:77:1 _croatian_ci:27:1 _czech_cs:2:4 _general_ci:9*:1 _hungarian_ci:21:1"),
    ("latin5", "ISO 8859-9 Turkish", 1, "_bin:78:1 _turkish_ci:30*:1"),
    ("latin7", "ISO 8859-13 Baltic", 1, "_bin:79:1 _estonian_cs:20:1 _general_ci:41*:1 _general_cs:42:1"),
    ("macce", "Mac Central European", 1, "_bin:43:1 _general_ci:38*:1"),
    ("macroman", "Mac West European", 1, "_bin:53:1 _general_ci:39*:1"),
    ("sjis", "Shift-JIS Japanese", 2, "_bin:88:1 _japanese_ci:13*:1"),
    ("swe7", "7bit Swedish", 1, "_bin:82:1 _swedish_ci:10*:1"),
    ("tis620", "TIS620 Thai", 1, "_bin:89:1 _thai_ci:18*:4"),
    ("ucs2", "UCS-2 Unicode", 2, "_bin:90:1 _croatian_ci:149:8 _czech_ci:138:8 _danish_ci:139:8 _esperanto_ci:145:8 _estonian_ci:134:8 _general_ci:35*:1 _general_mysql500_ci:159:1 _german2_ci:148:8 _hungarian_ci:146:8 _icelandic_ci:129:8 _latvian_ci:130:8 _lithuanian_ci:140:8 _persian_ci:144:8 _polish_ci:133:8 _romanian_ci:131:8 _roman_ci:143:8 _sinhala_ci:147:8 _slovak_ci:141:8 _slovenian_ci:132:8 _spanish2_ci:142:8 _spanish_ci:135:8 _swedish_ci:136:8 _turkish_ci:137:8 _unicode_520_ci:150:8 _unicode_ci:128:8 _vietnamese_ci:151:8"),
    ("ujis", "EUC-JP Japanese", 3, "_bin:91:1 _japanese_ci:12*:1"),
    ("utf16", "UTF-16 Unicode", 4, "_bin:55:1 _croatian_ci:122:8 _czech_ci:111:8 _danish_ci:112:8 _esperanto_ci:118:8 _estonian_ci:107:8 _general_ci:54*:1 _german2_ci:121:8 _hungarian_ci:119:8 _icelandic_ci:102:8 _latvian_ci:103:8 _lithuanian_ci:113:8 _persian_ci:117:8 _polish_ci:106:8 _romanian_ci:104:8 _roman_ci:116:8 _sinhala_ci:120:8 _slovak_ci:114:8 _slovenian_ci:105:8 _spanish2_ci:115:8 _spanish_ci:108:8 _swedish_ci:109:8 _turkish_ci:110:8 _unicode_520_ci:123:8 _unicode_ci:101:8 _vietnamese_ci:124:8"),
    ("utf16le", "UTF-16LE Unicode", 4, "_bin:62:1 _general_ci:56*:1"),
    ("utf32", "UTF-32 Unicode", 4, "_bin:61:1 _croatian_ci:181:8 _czech_ci:170:8 _danish_ci:171:8 _esperanto_ci:177:8 _estonian_ci:166:8 _general_ci:60*:1 _german2_ci:180:8 _hungarian_ci:178:8 _icelandic_ci:161:8 _latvian_ci:162:8 _lithuanian_ci:172:8 _persian_ci:176:8 _polish_ci:165:8 _romanian_ci:163:8 _roman_ci:175:8 _sinhala_ci:179:8 _slovak_ci:173:8 _slovenian_ci:164:8 _spanish2_ci:174:8 _spanish_ci:167:8 _swedish_ci:168:8 _turkish_ci:169:8 _unicode_520_ci:182:8 _unicode_ci:160:8 _vietnamese_ci:183:8"),
    ("utf8mb3", "UTF-8 Unicode", 3, "_bin:83:1 _croatian_ci:213:8 _czech_ci:202:8 _danish_ci:203:8 _esperanto_ci:209:8 _estonian_ci:198:8 _general_ci:33*:1 _general_mysql500_ci:223:1 _german2_ci:212:8 _hungarian_ci:210:8 _icelandic_ci:193:8 _latvian_ci:194:8 _lithuanian_ci:204:8 _persian_ci:208:8 _polish_ci:197:8 _romanian_ci:195:8 _roman_ci:207:8 _sinhala_ci:211:8 _slovak_ci:205:8 _slovenian_ci:196:8 _spanish2_ci:206:8 _spanish_ci:199:8 _swedish_ci:200:8 _tolower_ci:76:1 _turkish_ci:201:8 _unicode_520_ci:214:8 _unicode_ci:192:8 _vietnamese_ci:215:8"),
    ("utf8mb4", "UTF-8 Unicode", 4, "_0900_ai_ci:255*:0n _0900_as_ci:305:0n _0900_as_cs:278:0n _0900_bin:309:1n _bg_0900_ai_ci:318:0n _bg_0900_as_cs:319:0n _bin:46:1 _bs_0900_ai_ci:316:0n _bs_0900_as_cs:317:0n _croatian_ci:245:8 _cs_0900_ai_ci:266:0n _cs_0900_as_cs:289:0n _czech_ci:234:8 _danish_ci:235:8 _da_0900_ai_ci:267:0n _da_0900_as_cs:290:0n _de_pb_0900_ai_ci:256:0n _de_pb_0900_as_cs:279:0n _eo_0900_ai_ci:273:0n _eo_0900_as_cs:296:0n _esperanto_ci:241:8 _estonian_ci:230:8 _es_0900_ai_ci:263:0n _es_0900_as_cs:286:0n _es_trad_0900_ai_ci:270:0n _es_trad_0900_as_cs:293:0n _et_0900_ai_ci:262:0n _et_0900_as_cs:285:0n _general_ci:45:1 _german2_ci:244:8 _gl_0900_ai_ci:320:0n _gl_0900_as_cs:321:0n _hr_0900_ai_ci:275:0n _hr_0900_as_cs:298:0n _hungarian_ci:242:8 _hu_0900_ai_ci:274:0n _hu_0900_as_cs:297:0n _icelandic_ci:225:8 _is_0900_ai_ci:257:0n _is_0900_as_cs:280:0n _ja_0900_as_cs:303:0n _ja_0900_as_cs_ks:304:24n _latvian_ci:226:8 _la_0900_ai_ci:271:0n _la_0900_as_cs:294:0n _lithuanian_ci:236:8 _lt_0900_ai_ci:268:0n _lt_0900_as_cs:291:0n _lv_0900_ai_ci:258:0n _lv_0900_as_cs:281:0n _mn_cyrl_0900_ai_ci:322:0n _mn_cyrl_0900_as_cs:323:0n _nb_0900_ai_ci:310:0n _nb_0900_as_cs:311:0n _nn_0900_ai_ci:312:0n _nn_0900_as_cs:313:0n _persian_ci:240:8 _pl_0900_ai_ci:261:0n _pl_0900_as_cs:284:0n _polish_ci:229:8 _romanian_ci:227:8 _roman_ci:239:8 _ro_0900_ai_ci:259:0n _ro_0900_as_cs:282:0n _ru_0900_ai_ci:306:0n _ru_0900_as_cs:307:0n _sinhala_ci:243:8 _sk_0900_ai_ci:269:0n _sk_0900_as_cs:292:0n _slovak_ci:237:8 _slovenian_ci:228:8 _sl_0900_ai_ci:260:0n _sl_0900_as_cs:283:0n _spanish2_ci:238:8 _spanish_ci:231:8 _sr_latn_0900_ai_ci:314:0n _sr_latn_0900_as_cs:315:0n _sv_0900_ai_ci:264:0n _sv_0900_as_cs:287:0n _swedish_ci:232:8 _tr_0900_ai_ci:265:0n _tr_0900_as_cs:288:0n _turkish_ci:233:8 _unicode_520_ci:246:8 _unicode_ci:224:8 _vietnamese_ci:247:8 _vi_0900_ai_ci:277:0n _vi_0900_as_cs:300:0n _zh_0900_as_cs:308:0n"),
];

pub(crate) struct Collation {
    pub name: String,
    pub charset: &'static str,
    pub id: u64,
    pub default: bool,
    pub sort: u64,
    pub pad: &'static str,
}

/// All collations, by name.
pub(crate) fn collations() -> Vec<Collation> {
    let mut out = Vec::new();
    for (set, _, _, list) in SETS {
        for c in list.split(' ') {
            let mut p = c.split(':');
            let (tail, id, sort) = (p.next().unwrap_or(""), p.next().unwrap_or(""), p.next().unwrap_or(""));
            out.push(Collation {
                name: format!("{}{}", set, tail),
                charset: set,
                id: id.trim_end_matches('*').parse().unwrap_or(0),
                default: id.ends_with('*'),
                sort: sort.trim_end_matches('n').parse().unwrap_or(0),
                pad: if sort.ends_with('n') { "NO PAD" } else { "PAD SPACE" },
            });
        }
    }
    out
}

fn text(t: &str) -> Value {
    Value::Text(t.into())
}

/// Name, description, default collation, bytes a character at most.
pub(crate) fn character_sets() -> Vec<Vec<Value>> {
    let all = collations();
    SETS.iter()
        .map(|(n, d, m, _)| {
            let c = all.iter().find(|c| c.charset == *n && c.default).map_or("", |c| c.name.as_str());
            vec![text(n), text(d), text(c), Value::UInt(u64::from(*m))]
        })
        .collect()
}

/// SHOW COLLATION.
pub(crate) fn show_collation() -> Vec<Vec<Value>> {
    collations().iter().map(|c| vec![text(&c.name), text(c.charset), Value::UInt(c.id), text(if c.default { "Yes" } else { "" }), text("Yes"), Value::UInt(c.sort), text(c.pad)]).collect()
}

/// The columns of a SHOW that has nothing to show here: nadb has no such
/// thing, or keeps none. None: nadb does not answer it.
pub(crate) fn nothing_of(what: &str) -> Option<&'static [&'static str]> {
    Some(match what {
        "TRIGGERS" => &["Trigger", "Event", "Table", "Statement", "Timing", "Created", "sql_mode", "Definer", "character_set_client", "collation_connection", "Database Collation"],
        "EVENTS" => &["Db", "Name", "Definer", "Time zone", "Type", "Execute at", "Interval value", "Interval field", "Starts", "Ends", "Status", "Originator", "character_set_client", "collation_connection", "Database Collation"],
        "FUNCTION" | "PROCEDURE" => &["Db", "Name", "Type", "Definer", "Modified", "Created", "Security_type", "Comment", "character_set_client", "collation_connection", "Database Collation"],
        "OPEN" => &["Database", "Table", "In_use", "Name_locked"],
        "PROFILES" => &["Query_ID", "Duration", "Query"],
        // (Its counters are not MySQL's.)
        "STATUS" => &["Variable_name", "Value"],
        _ => return None,
    })
}

/// The point, and what stands between groups of digits, of a locale (None:
/// no such locale); `true`: the Indian way, 12,34,567.
pub(crate) fn locale(name: &str) -> Option<(char, Option<char>, bool)> {
    const LIKE_US: &str = " ar_AE ar_BH ar_DZ ar_EG ar_IN ar_IQ ar_JO ar_KW ar_LB ar_LY ar_MA ar_OM ar_QA ar_SD ar_SY ar_TN ar_YE en_AU en_CA en_GB en_NZ en_PH en_US en_ZA en_ZW es_DO es_GT es_HN es_MX es_NI es_PA es_PE es_PR es_SV es_US gu_IN he_IL hi_IN ja_JP ko_KR ms_MY th_TH ur_PK zh_CN zh_HK zh_TW ";
    const COMMA: &str = " ca_ES de_AT el_GR eu_ES fr_BE fr_CA fr_CH fr_FR fr_LU gl_ES hr_HR it_IT nl_BE nl_NL pl_PL pt_BR pt_PT sl_SI ";
    const DOTS: &str = " be_BY da_DK de_BE de_DE de_LU es_AR es_BO es_CL es_CO es_EC es_ES es_PY es_UY es_VE fo_FO hu_HU id_ID is_IS lt_LT mn_MN nb_NO no_NO ro_RO ru_UA sq_AL tr_TR uk_UA vi_VN ";
    const SPACES: &str = " cs_CZ es_CR et_EE fi_FI lv_LV mk_MK ru_RU sk_SK sv_FI sv_SE ";
    let key = format!(" {} ", name.to_ascii_lowercase());
    let is = |l: &str| !name.contains(' ') && l.to_ascii_lowercase().contains(&key);
    Some(match () {
        _ if is(LIKE_US) => ('.', Some(','), false),
        _ if is(COMMA) => (',', None, false),
        _ if is(DOTS) => (',', Some('.'), false),
        _ if is(SPACES) => (',', Some(' '), false),
        _ if is(" en_IN ta_IN te_IN ") => ('.', Some(','), true),
        _ if is(" ar_SA sr_RS ") => ('.', None, false),
        _ if is(" de_CH ") => ('.', Some('\''), false),
        _ if is(" it_CH rm_CH ") => (',', Some('\''), false),
        _ if is(" bg_BG ") => (',', Some('\0'), false),
        _ => return None,
    })
}
