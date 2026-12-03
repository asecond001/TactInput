import Foundation

/// Curated 5-option symbol variant sets revealed when swiping upward on a letter key.
public enum SwipeUpSymbolCatalog {
    public static func variants(for keyId: String, isChinese: Bool) -> [String] {
        switch keyId.lowercased() {
        case "q": return ["1", "①", "一", "Ⅰ", "¹"]
        case "w": return ["2", "②", "二", "Ⅱ", "²"]
        case "e": return ["3", "③", "三", "Ⅲ", "³"]
        case "r": return ["4", "④", "四", "Ⅳ", "⁴"]
        case "t": return ["5", "⑤", "五", "Ⅴ", "⁵"]
        case "y": return ["6", "⑥", "六", "Ⅵ", "⁶"]
        case "u": return ["7", "⑦", "七", "Ⅶ", "⁷"]
        case "i": return ["8", "⑧", "八", "Ⅷ", "⁸"]
        case "o": return ["9", "⑨", "九", "Ⅸ", "⁹"]
        case "p": return ["0", "°", "〇", "零", "⁰"]

        case "a": return ["@", "®", "©", "™", "§"]
        case "s": return ["#", "№", "§", "♯", "♭"]
        case "d": return ["$", "¥", "€", "£", "¢"]
        case "f": return ["%", "‰", "‱", "℃", "℉"]
        case "g": return ["&", "|", "^", "~", "§"]
        case "h": return ["*", "×", "·", "★", "☆"]
        case "j": return ["-", "—", "–", "_", "～"]
        case "k": return ["+", "±", "÷", "×", "√"]
        case "l": return ["=", "≠", "≈", "≤", "≥"]

        case "z": return isChinese ? ["！", "!", "？！", "¡", "‼"] : ["!", "！", "?!", "¡", "‼"]
        case "x": return isChinese ? ["？", "?", "！？", "¿", "…"] : ["?", "？", "!?", "¿", "..."]
        case "c": return isChinese ? ["，", "、", ",", "「", "」"] : [",", "，", "、", "'", "\""]
        case "v": return isChinese ? ["。", "……", "·", ".", "—"] : [".", "。", "...", "·", "—"]
        case "b": return ["/", "\\", "|", "÷", "、"]
        case "n": return isChinese ? ["：", ":", "“", "”", "‘"] : [":", "：", "\"", "'", "`"]
        case "m": return isChinese ? ["；", ";", "（", "）", "【"] : [";", "；", "(", ")", "["]

        default: return []
        }
    }
}
