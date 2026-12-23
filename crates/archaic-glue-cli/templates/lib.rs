//! What this function does, in a sentence.
use archaic_glue::GlueError;
use archaic_ports::Lines;

archaic_glue::params!();

/// Every reading as sure as it was, times `factor`.
#[archaic_glue::function(name = "{name}", output = "page")]
pub fn run(mut page: Lines, params: &Params) -> Result<Lines, GlueError> {
    let words = page.lines.iter_mut().flat_map(|line| &mut line.words);
    for reading in words.flat_map(|word| &mut word.readings) {
        reading.wc *= params.factor;
    }
    Ok(page)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_without_lines_stays_empty() {
        let page = Lines::new(vec![]);
        let params = Params { factor: 0.5 };
        assert_eq!(run(page.clone(), &params).unwrap(), page);
    }
}
