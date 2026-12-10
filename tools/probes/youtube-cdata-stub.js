// A stand-in for the missing `CDATASection` interface, for swb before M20
// step 2 (an `--init-script`; docs/testing.md, "The YouTube watch page").
// Without it, the page's ShadyDOM polyfill throws and YouTube's app does not
// start.
if (typeof CDATASection === 'undefined') {
  window.CDATASection = class CDATASection extends Text {};
}
