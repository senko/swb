//! `--init-script FILE` (headless and window): a script that runs before
//! every other script of the page, as the replay tool's `--init-script` does
//! in Chromium (`tools/player/player-log.js`, `tools/player/gui-marks.js`,
//! docs/testing.md "The videojs.org player"). The fetcher
//! (`swb_automation::InitScriptFetcher`, also used by the automation tests)
//! inserts the file as an inline `script` at the start of the `head` of the
//! document that the command line names; frames and other documents are not
//! changed. The wrapper sits on the fetcher, so the window needs no other
//! change.

use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use swb_automation::InitScriptFetcher;
use swb_net::{Fetcher, Url};

/// `fetcher`, with the script in `file` (`--init-script`) inserted into the
/// document at `url`; `fetcher` itself without a file.
pub(crate) fn wrap(
    fetcher: Arc<dyn Fetcher>,
    file: Option<&Path>,
    url: Option<&Url>,
) -> Result<Arc<dyn Fetcher>> {
    let Some(file) = file else {
        return Ok(fetcher);
    };
    let Some(url) = url else {
        bail!("--init-script needs a URL");
    };
    let script =
        std::fs::read_to_string(file).with_context(|| format!("cannot read {}", file.display()))?;
    Ok(Arc::new(InitScriptFetcher::new(
        fetcher,
        url.clone(),
        script,
    )))
}
