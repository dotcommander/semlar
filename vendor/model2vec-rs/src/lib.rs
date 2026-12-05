mod fast_unigram;
mod fast_wordpiece;
pub mod model;
mod piece_table;
mod trie;

/// Token-only accounting with the same compatibility rules as framed base models.
pub struct ReviewTokenizer {
    tokenizer: tokenizers::Tokenizer,
    compatibility: Option<fast_wordpiece::FastWordPiece>,
    independent: bool,
}

impl ReviewTokenizer {
    pub fn new(tokenizer: &tokenizers::Tokenizer, framed: bool) -> anyhow::Result<Self> {
        let mut tokenizer = tokenizer.clone();
        tokenizer.with_padding(None);
        tokenizer
            .with_truncation(None)
            .map_err(|error| anyhow::anyhow!("{error}"))?;
        if framed {
            use tokenizers::normalizers::NormalizerWrapper::BertNormalizer;
            if let Some(BertNormalizer(normalizer)) = tokenizer.get_normalizer()
                && normalizer.strip_accents != Some(false)
            {
                let mut normalizer = normalizer.clone();
                normalizer.strip_accents = Some(false);
                tokenizer
                    .with_normalizer(Some(normalizer))
                    .map_err(|error| anyhow::anyhow!("{error}"))?;
            }
        }
        let wordpiece = fast_wordpiece::FastWordPiece::from_tokenizer(&tokenizer);
        let independent = wordpiece
            .as_ref()
            .is_some_and(|wp| wp.newline_separates_tokens);
        let compatibility = if framed {
            Some(wordpiece.ok_or_else(|| anyhow::anyhow!("expected WordPiece tokenizer"))?)
        } else {
            None
        };
        Ok(Self {
            tokenizer,
            compatibility,
            independent,
        })
    }

    pub fn tokens(&self, text: &str) -> anyhow::Result<usize> {
        match &self.compatibility {
            Some(wordpiece) => Ok(wordpiece.sem_ids(text, 2, 3, usize::MAX).len() - 2),
            None => self
                .tokenizer
                .encode(text, false)
                .map(|encoding| encoding.len())
                .map_err(|error| anyhow::anyhow!("counting review tokens: {error}")),
        }
    }

    pub fn independent_section(&self, text: &str) -> bool {
        match &self.compatibility {
            Some(_) => !fast_wordpiece::contains_literal(text),
            None => self.independent,
        }
    }
}
