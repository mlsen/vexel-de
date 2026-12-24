//! Letters with their accents as single characters (canonical composition).
//!
//! Files from a Mac spell "ü" as "u" and a combining diaeresis. Fonts draw the single
//! character best, and the search has to find one with the other.

/// The single character for `base` with the combining mark `mark` on it, if there is one.
pub fn compose(base: char, mark: char) -> Option<char> {
    let i = MARKS.binary_search_by_key(&mark, |&(m, _)| m).ok()?;
    let mut chars = MARKS[i].1.chars();
    while let (Some(b), Some(composed)) = (chars.next(), chars.next()) {
        if b == base {
            return Some(composed);
        }
    }
    None
}

/// For every combining mark the letters it goes on, each followed by the composed character.
/// All canonical pairs of Unicode 15.0.0 whose second character is a combining mark:
/// `unicodedata` of Python, without the composition exclusions.
const MARKS: &[(char, &str)] = &[
    ('\u{300}', "AÀEÈIÌOÒUÙaàeèiìoòuùÜǛüǜNǸnǹЕЀИЍеѐиѝĒḔēḕŌṐōṑWẀwẁÂẦâầĂẰăằÊỀêềÔỒôồƠỜơờƯỪưừYỲyỳἀἂἁἃἈἊἉἋἐἒἑἓἘἚἙἛἠἢἡἣἨἪἩἫἰἲἱἳἸἺἹἻὀὂὁὃὈὊὉὋὐὒὑὓὙὛὠὢὡὣὨὪὩὫαὰεὲηὴιὶοὸυὺωὼΑᾺΕῈΗῊ᾿῍ϊῒΙῚ῾῝ϋῢΥῪ¨῭ΟῸΩῺ"),
    ('\u{301}', "AÁEÉIÍOÓUÚYÝaáeéiíoóuúyýCĆcćLĹlĺNŃnńRŔrŕSŚsśZŹzźÜǗüǘGǴgǵÅǺåǻÆǼæǽØǾøǿ¨΅ΑΆΕΈΗΉΙΊΟΌΥΎΩΏϊΐαάεέηήιίϋΰοόυύωώϒϓГЃКЌгѓкќÇḈçḉĒḖēḗÏḮïḯKḰkḱMḾmḿÕṌõṍŌṒōṓPṔpṕŨṸũṹWẂwẃÂẤâấĂẮăắÊẾêếÔỐôốƠỚơớƯỨưứἀἄἁἅἈἌἉἍἐἔἑἕἘἜἙἝἠἤἡἥἨἬἩἭἰἴἱἵἸἼἹἽὀὄὁὅὈὌὉὍὐὔὑὕὙὝὠὤὡὥὨὬὩὭ᾿῎῾῞"),
    ('\u{302}', "AÂEÊIÎOÔUÛaâeêiîoôuûCĈcĉGĜgĝHĤhĥJĴjĵSŜsŝWŴwŵYŶyŷZẐzẑẠẬạậẸỆẹệỌỘọộ"),
    ('\u{303}', "AÃNÑOÕaãnñoõIĨiĩUŨuũVṼvṽÂẪâẫĂẴăẵEẼeẽÊỄêễÔỖôỗƠỠơỡƯỮưữYỸyỹ"),
    ('\u{304}', "AĀaāEĒeēIĪiīOŌoōUŪuūÜǕüǖÄǞäǟȦǠȧǡÆǢæǣǪǬǫǭÖȪöȫÕȬõȭȮȰȯȱYȲyȳИӢиӣУӮуӯGḠgḡḶḸḷḹṚṜṛṝαᾱΑᾹιῑΙῙυῡΥῩ"),
    ('\u{306}', "AĂaăEĔeĕGĞgğIĬiĭOŎoŏUŬuŭУЎИЙийуўЖӁжӂАӐаӑЕӖеӗȨḜȩḝẠẶạặαᾰΑᾸιῐΙῘυῠΥῨ"),
    ('\u{307}', "CĊcċEĖeėGĠgġIİZŻzżAȦaȧOȮoȯBḂbḃDḊdḋFḞfḟHḢhḣMṀmṁNṄnṅPṖpṗRṘrṙSṠsṡŚṤśṥŠṦšṧṢṨṣṩTṪtṫWẆwẇXẊxẋYẎyẏſẛ"),
    ('\u{308}', "AÄEËIÏOÖUÜaäeëiïoöuüyÿYŸΙΪΥΫιϊυϋϒϔЕЁІЇеёіїАӒаӓӘӚәӛЖӜжӝЗӞзӟИӤиӥОӦоӧӨӪөӫЭӬэӭУӰуӱЧӴчӵЫӸыӹHḦhḧÕṎõṏŪṺūṻWẄwẅXẌxẍtẗ"),
    ('\u{309}', "AẢaảÂẨâẩĂẲăẳEẺeẻÊỂêểIỈiỉOỎoỏÔỔôổƠỞơởUỦuủƯỬưửYỶyỷ"),
    ('\u{30a}', "AÅaåUŮuůwẘyẙ"),
    ('\u{30b}', "OŐoőUŰuűУӲуӳ"),
    ('\u{30c}', "CČcčDĎdďEĚeěLĽlľNŇnňRŘrřSŠsšTŤtťZŽzžAǍaǎIǏiǐOǑoǒUǓuǔÜǙüǚGǦgǧKǨkǩƷǮʒǯjǰHȞhȟ"),
    ('\u{30f}', "AȀaȁEȄeȅIȈiȉOȌoȍRȐrȑUȔuȕѴѶѵѷ"),
    ('\u{311}', "AȂaȃEȆeȇIȊiȋOȎoȏRȒrȓUȖuȗ"),
    ('\u{313}', "αἀΑἈεἐΕἘηἠΗἨιἰΙἸοὀΟὈυὐωὠΩὨρῤ"),
    ('\u{314}', "αἁΑἉεἑΕἙηἡΗἩιἱΙἹοὁΟὉυὑΥὙωὡΩὩρῥΡῬ"),
    ('\u{31b}', "OƠoơUƯuư"),
    ('\u{323}', "BḄbḅDḌdḍHḤhḥKḲkḳLḶlḷMṂmṃNṆnṇRṚrṛSṢsṣTṬtṭVṾvṿWẈwẉZẒzẓAẠaạEẸeẹIỊiịOỌoọƠỢơợUỤuụƯỰưựYỴyỵ"),
    ('\u{324}', "UṲuṳ"),
    ('\u{325}', "AḀaḁ"),
    ('\u{326}', "SȘsșTȚtț"),
    ('\u{327}', "CÇcçGĢgģKĶkķLĻlļNŅnņRŖrŗSŞsşTŢtţEȨeȩDḐdḑHḨhḩ"),
    ('\u{328}', "AĄaąEĘeęIĮiįUŲuųOǪoǫ"),
    ('\u{32d}', "DḒdḓEḘeḙLḼlḽNṊnṋTṰtṱUṶuṷ"),
    ('\u{32e}', "HḪhḫ"),
    ('\u{330}', "EḚeḛIḬiḭUṴuṵ"),
    ('\u{331}', "BḆbḇDḎdḏKḴkḵLḺlḻNṈnṉRṞrṟTṮtṯZẔzẕhẖ"),
    ('\u{338}', "\u{2190}\u{219a}\u{2192}\u{219b}\u{2194}\u{21ae}\u{21d0}\u{21cd}\u{21d4}\u{21ce}\u{21d2}\u{21cf}\u{2203}\u{2204}\u{2208}\u{2209}\u{220b}\u{220c}\u{2223}\u{2224}\u{2225}\u{2226}\u{223c}\u{2241}\u{2243}\u{2244}\u{2245}\u{2247}\u{2248}\u{2249}=\u{2260}\u{2261}\u{2262}\u{224d}\u{226d}<\u{226e}>\u{226f}\u{2264}\u{2270}\u{2265}\u{2271}\u{2272}\u{2274}\u{2273}\u{2275}\u{2276}\u{2278}\u{2277}\u{2279}\u{227a}\u{2280}\u{227b}\u{2281}\u{2282}\u{2284}\u{2283}\u{2285}\u{2286}\u{2288}\u{2287}\u{2289}\u{22a2}\u{22ac}\u{22a8}\u{22ad}\u{22a9}\u{22ae}\u{22ab}\u{22af}\u{227c}\u{22e0}\u{227d}\u{22e1}\u{2291}\u{22e2}\u{2292}\u{22e3}\u{22b2}\u{22ea}\u{22b3}\u{22eb}\u{22b4}\u{22ec}\u{22b5}\u{22ed}"),
    ('\u{342}', "ἀἆἁἇἈἎἉἏἠἦἡἧἨἮἩἯἰἶἱἷἸἾἹἿὐὖὑὗὙὟὠὦὡὧὨὮὩὯαᾶ¨῁ηῆ᾿῏ιῖϊῗ῾῟υῦϋῧωῶ"),
    ('\u{345}', "ἀᾀἁᾁἂᾂἃᾃἄᾄἅᾅἆᾆἇᾇἈᾈἉᾉἊᾊἋᾋἌᾌἍᾍἎᾎἏᾏἠᾐἡᾑἢᾒἣᾓἤᾔἥᾕἦᾖἧᾗἨᾘἩᾙἪᾚἫᾛἬᾜἭᾝἮᾞἯᾟὠᾠὡᾡὢᾢὣᾣὤᾤὥᾥὦᾦὧᾧὨᾨὩᾩὪᾪὫᾫὬᾬὭᾭὮᾮὯᾯὰᾲαᾳάᾴᾶᾷΑᾼὴῂηῃήῄῆῇΗῌὼῲωῳώῴῶῷΩῼ"),
    ('\u{653}', "\u{627}\u{622}"),
    ('\u{654}', "\u{627}\u{623}\u{648}\u{624}\u{64a}\u{626}\u{6d5}\u{6c0}\u{6c1}\u{6c2}\u{6d2}\u{6d3}"),
    ('\u{655}', "\u{627}\u{625}"),
    ('\u{93c}', "\u{928}\u{929}\u{930}\u{931}\u{933}\u{934}"),
    ('\u{c56}', "\u{c46}\u{c48}"),
    ('\u{dca}', "\u{dd9}\u{dda}\u{ddc}\u{ddd}"),
    ('\u{3099}', "\u{304b}\u{304c}\u{304d}\u{304e}\u{304f}\u{3050}\u{3051}\u{3052}\u{3053}\u{3054}\u{3055}\u{3056}\u{3057}\u{3058}\u{3059}\u{305a}\u{305b}\u{305c}\u{305d}\u{305e}\u{305f}\u{3060}\u{3061}\u{3062}\u{3064}\u{3065}\u{3066}\u{3067}\u{3068}\u{3069}\u{306f}\u{3070}\u{3072}\u{3073}\u{3075}\u{3076}\u{3078}\u{3079}\u{307b}\u{307c}\u{3046}\u{3094}\u{309d}\u{309e}\u{30ab}\u{30ac}\u{30ad}\u{30ae}\u{30af}\u{30b0}\u{30b1}\u{30b2}\u{30b3}\u{30b4}\u{30b5}\u{30b6}\u{30b7}\u{30b8}\u{30b9}\u{30ba}\u{30bb}\u{30bc}\u{30bd}\u{30be}\u{30bf}\u{30c0}\u{30c1}\u{30c2}\u{30c4}\u{30c5}\u{30c6}\u{30c7}\u{30c8}\u{30c9}\u{30cf}\u{30d0}\u{30d2}\u{30d3}\u{30d5}\u{30d6}\u{30d8}\u{30d9}\u{30db}\u{30dc}\u{30a6}\u{30f4}\u{30ef}\u{30f7}\u{30f0}\u{30f8}\u{30f1}\u{30f9}\u{30f2}\u{30fa}\u{30fd}\u{30fe}"),
    ('\u{309a}', "\u{306f}\u{3071}\u{3072}\u{3074}\u{3075}\u{3077}\u{3078}\u{307a}\u{307b}\u{307d}\u{30cf}\u{30d1}\u{30d2}\u{30d4}\u{30d5}\u{30d7}\u{30d8}\u{30da}\u{30db}\u{30dd}"),
    ('\u{110ba}', "\u{11099}\u{1109a}\u{1109b}\u{1109c}\u{110a5}\u{110ab}"),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn composes_letters_and_accents() {
        assert_eq!(compose('u', '\u{308}'), Some('ü'));
        assert_eq!(compose('A', '\u{30a}'), Some('Å'));
        assert_eq!(compose('ạ', '\u{302}'), Some('ậ'));
        assert_eq!(compose('и', '\u{306}'), Some('й'));
        assert_eq!(compose('x', '\u{301}'), None);
        assert_eq!(compose('u', 'x'), None);
        assert!(MARKS.is_sorted_by_key(|&(m, _)| m));
        assert!(MARKS.iter().all(|(_, s)| s.chars().count() % 2 == 0));
    }
}
