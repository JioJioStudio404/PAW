// @ts-check
/**
 * Cloudflare 机房(IATA 三字码)→ [国家代码, 中文名, English]。
 *
 * ⭐ 一份表,两处用:界面(`ip-optimize.js` 的 `coloLabel`)显示机房名与国旗;后端生成 IP 优选订阅时按它给节点名
 * 加国旗(`src-tauri/src/core/ip_optimize/colo.rs` 编译时读进这个文件)。
 * ⛔ 所以下面花括号里(到文件末尾的 `);` 为止)必须是合法 JSON:键与字符串用双引号,最后一项后面不加逗号。
 * @module ui/cf-colos
 */

/** @type {Readonly<Record<string, [string, string, string]>>} */
export const CF_COLOS = Object.freeze({
    "HKG": ["hk", "香港", "Hong Kong"], "MFM": ["mo", "澳门", "Macau"], "TPE": ["tw", "台北", "Taipei"],
    "KHH": ["tw", "高雄", "Kaohsiung"], "NRT": ["jp", "东京", "Tokyo"], "HND": ["jp", "东京", "Tokyo"],
    "KIX": ["jp", "大阪", "Osaka"], "FUK": ["jp", "福冈", "Fukuoka"], "OKA": ["jp", "那霸", "Naha"],
    "ICN": ["kr", "首尔", "Seoul"], "SIN": ["sg", "新加坡", "Singapore"], "KUL": ["my", "吉隆坡", "Kuala Lumpur"],
    "BKK": ["th", "曼谷", "Bangkok"], "MNL": ["ph", "马尼拉", "Manila"], "CGK": ["id", "雅加达", "Jakarta"],
    "SGN": ["vn", "胡志明市", "Ho Chi Minh City"], "HAN": ["vn", "河内", "Hanoi"], "BOM": ["in", "孟买", "Mumbai"],
    "DEL": ["in", "新德里", "New Delhi"], "MAA": ["in", "金奈", "Chennai"], "DXB": ["ae", "迪拜", "Dubai"],
    "SYD": ["au", "悉尼", "Sydney"], "MEL": ["au", "墨尔本", "Melbourne"], "AKL": ["nz", "奥克兰", "Auckland"],
    "LAX": ["us", "洛杉矶", "Los Angeles"], "SJC": ["us", "圣何塞", "San Jose"], "SFO": ["us", "旧金山", "San Francisco"],
    "SEA": ["us", "西雅图", "Seattle"], "PDX": ["us", "波特兰", "Portland"], "LAS": ["us", "拉斯维加斯", "Las Vegas"],
    "PHX": ["us", "凤凰城", "Phoenix"], "DEN": ["us", "丹佛", "Denver"], "DFW": ["us", "达拉斯", "Dallas"],
    "IAH": ["us", "休斯敦", "Houston"], "ORD": ["us", "芝加哥", "Chicago"], "ATL": ["us", "亚特兰大", "Atlanta"],
    "MIA": ["us", "迈阿密", "Miami"], "IAD": ["us", "阿什本", "Ashburn"], "EWR": ["us", "纽瓦克", "Newark"],
    "BOS": ["us", "波士顿", "Boston"], "YYZ": ["ca", "多伦多", "Toronto"], "YVR": ["ca", "温哥华", "Vancouver"],
    "YUL": ["ca", "蒙特利尔", "Montreal"], "LHR": ["gb", "伦敦", "London"], "MAN": ["gb", "曼彻斯特", "Manchester"],
    "DUB": ["ie", "都柏林", "Dublin"], "AMS": ["nl", "阿姆斯特丹", "Amsterdam"], "FRA": ["de", "法兰克福", "Frankfurt"],
    "MUC": ["de", "慕尼黑", "Munich"], "CDG": ["fr", "巴黎", "Paris"], "MRS": ["fr", "马赛", "Marseille"],
    "MAD": ["es", "马德里", "Madrid"], "MXP": ["it", "米兰", "Milan"], "ZRH": ["ch", "苏黎世", "Zurich"],
    "VIE": ["at", "维也纳", "Vienna"], "WAW": ["pl", "华沙", "Warsaw"], "ARN": ["se", "斯德哥尔摩", "Stockholm"],
    "CPH": ["dk", "哥本哈根", "Copenhagen"], "HEL": ["fi", "赫尔辛基", "Helsinki"], "IST": ["tr", "伊斯坦布尔", "Istanbul"],
    "GRU": ["br", "圣保罗", "São Paulo"], "JNB": ["za", "约翰内斯堡", "Johannesburg"]
});
