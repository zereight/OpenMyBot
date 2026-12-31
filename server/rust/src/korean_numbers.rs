//! Numbers of a Korean text written the way they are said. The natural voice slurs digits: 46개 came out as "40여 개".

const UNITS: [&str; 10] = [
    "", "한", "두", "세", "네", "다섯", "여섯", "일곱", "여덟", "아홉",
];
const TENS: [&str; 10] = [
    "", "열", "스물", "서른", "마흔", "쉰", "예순", "일흔", "여든", "아흔",
];
const DIGITS: [&str; 10] = ["영", "일", "이", "삼", "사", "오", "육", "칠", "팔", "구"];
const COUNTED: [&str; 16] = [
    "개", "명", "시", "가지", "군데", "곳", "건", "달", "줄", "살", "마리", "번째", "문장", "사람",
    "종류", "차례",
];
const NOT_COUNTED: [&str; 4] = ["개월", "개년", "개국", "달러"];

pub fn said(text: &str) -> String {
    let mut out = String::with_capacity(text.len() * 2);
    let mut rest = text;
    while let Some(at) = rest.find(|c: char| c.is_ascii_digit()) {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let whole = whole(&mut rest);
        let mut parts = Vec::new();
        while let Some(after) = rest.strip_prefix('.')
            && after.starts_with(|c: char| c.is_ascii_digit())
        {
            rest = after;
            parts.push(digits(&mut rest));
        }
        if out.ends_with(|c: char| c.is_ascii_alphabetic()) {
            out.push(' ');
        }
        if parts.is_empty() {
            out.push_str(&counted(&whole, rest));
        } else {
            out.push_str(&sino(&whole));
            for part in &parts {
                out.push_str(" 점 ");
                out.push_str(&each(part));
            }
        }
        if let Some(after) = rest.strip_prefix('%') {
            out.push_str(" 퍼센트");
            rest = after;
        }
    }
    out + rest
}

fn digits(rest: &mut &str) -> String {
    let end = rest
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(rest.len());
    let (taken, left) = rest.split_at(end);
    *rest = left;
    taken.to_owned()
}

fn whole(rest: &mut &str) -> String {
    let mut whole = digits(rest);
    while whole.len() <= 15
        && let Some(mut after) = rest.strip_prefix(',')
        && let group = digits(&mut after)
        && group.len() == 3
    {
        whole += &group;
        *rest = after;
    }
    whole
}

fn counted(whole: &str, after: &str) -> String {
    let starts = |words: &[&str]| words.iter().any(|word| after.starts_with(word));
    let most = match after.starts_with('시') && !after.starts_with("시간") {
        true => 12,
        false => 99,
    };
    match whole.parse::<usize>() {
        Ok(6) if after.starts_with('월') => "유".into(),
        Ok(10) if after.starts_with('월') => "시".into(),
        Ok(20) if starts(&COUNTED) => "스무 ".into(),
        Ok(n) if (1..=most).contains(&n) && starts(&COUNTED) && !starts(&NOT_COUNTED) => {
            format!("{}{} ", TENS[n / 10], UNITS[n % 10])
        }
        _ => sino(whole),
    }
}

fn each(digits: &str) -> String {
    digits
        .bytes()
        .map(|digit| DIGITS[usize::from(digit - b'0')])
        .collect()
}

fn sino(whole: &str) -> String {
    if whole == "0" || whole.starts_with('0') || whole.len() > 16 {
        return each(whole);
    }
    let mut groups = Vec::new();
    let mut left = whole.parse::<u64>().unwrap_or_default();
    for name in ["", "만", "억", "조"] {
        let group = left % 10_000;
        left /= 10_000;
        if group == 1 && name == "만" && left == 0 {
            groups.push(name.to_owned());
        } else if group > 0 {
            groups.push(under_ten_thousand(group) + name);
        }
    }
    groups.reverse();
    groups.join(" ")
}

fn under_ten_thousand(number: u64) -> String {
    let mut out = String::new();
    for (size, name) in [(1000, "천"), (100, "백"), (10, "십"), (1, "")] {
        let digit = number / size % 10;
        if digit > 1 || (digit == 1 && size == 1) {
            out += DIGITS[digit as usize];
        }
        if digit > 0 {
            out += name;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::said;

    #[test]
    fn numbers_are_written_as_they_are_said() {
        for (written, spoken) in [
            ("테스트 48개 중 46개", "테스트 마흔여덟 개 중 마흔여섯 개"),
            (
                "파일 212개, 20명, 3개월, 5달러",
                "파일 이백십이개, 스무 명, 삼개월, 오달러",
            ),
            ("3.2초에서 0.4초로", "삼 점 이초에서 영 점 사초로"),
            (
                "2026년 6월 10일, 10월 1일",
                "이천이십육년 유월 십일, 시월 일일",
            ),
            (
                "오후 3시 15분, 14시, 24시간",
                "오후 세 시 십오분, 십사시, 스물네 시간",
            ),
            ("12,345원과 1,0원", "만 이천삼백사십오원과 일,영원"),
            ("1억 원, 100000001건", "일억 원, 일억 일건"),
            (
                "v2.3.1은 500 오류, 4%.",
                "v 이 점 삼 점 일은 오백 오류, 사 퍼센트.",
            ),
            (
                "007, 12345678901234567890",
                "영영칠, 일이삼사오육칠팔구영일이삼사오육칠팔구영",
            ),
            ("숫자 없음", "숫자 없음"),
        ] {
            assert_eq!(said(written), spoken);
        }
    }
}
