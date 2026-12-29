// A small reader of HTML for tests of the built page.

const space = (c) => /\s/.test(c);

/**
 * The page's tags, read from left to right. Text and comments are passed over,
 * an end tag is listed as `/name`, and `body` is what a script or style holds.
 */
export function readTags(html) {
  const lower = html.replace(/[A-Z]/g, (c) => c.toLowerCase());
  const tags = [];
  let at = 0;
  const skip = (test) => {
    while (at < html.length && test(html[at])) at += 1;
  };
  /** From here to the next space or one of `stops`, in lower case. */
  const word = (stops) => {
    const from = at;
    skip((c) => !space(c) && !stops.includes(c));
    return lower.slice(from, at);
  };
  /** Moves past the next `end`, and says where that began. */
  const past = (end, from = at) => {
    const found = lower.indexOf(end, from);
    if (found < 0) throw new Error(`no ${end} after: ${html.slice(at, at + 60)}`);
    at = found + end.length;
    return found;
  };
  const value = () => {
    const quote = html[at];
    if (quote === '"' || quote === "'") {
      const from = at + 1;
      return html.slice(from, past(quote, from));
    }
    const from = at;
    skip((c) => !space(c) && c !== '>');
    return html.slice(from, at);
  };
  while ((at = html.indexOf('<', at)) >= 0) {
    const next = html[at + 1] ?? '';
    const closing = next === '/';
    if (html.startsWith('<!--', at)) {
      // `<!-->` and `<!--->` are whole comments, and `--!>` ends one too.
      const bang = html.indexOf('--!>', at + 4);
      const dashes = html.indexOf('-->', at + 2);
      if (bang >= 0 && (dashes < 0 || bang < dashes)) at = bang + 4;
      else past('-->', at + 2);
    } else if (!/[a-z]/i.test(closing ? (html[at + 2] ?? '') : next)) {
      // `<!x`, `<?x` and `</ x` are comments to the next `>`; any other `<` is text.
      if (next === '!' || next === '?' || closing) past('>');
      else at += 1;
    } else {
      // An end tag is read like any other, so a `>` in quotes does not end it.
      at += closing ? 2 : 1;
      const tag = { name: (closing ? '/' : '') + word('/>'), attrs: {}, body: '' };
      for (;;) {
        skip((c) => space(c) || c === '/');
        if (at >= html.length) throw new Error(`a tag without an end: ${tag.name}`);
        if (html[at] === '>') break;
        const from = at++;
        word('/>=');
        const name = lower.slice(from, at);
        skip(space);
        let given = '';
        if (html[at] === '=') {
          at += 1;
          skip(space);
          given = value();
        }
        // Of an attribute written twice the browser keeps the first.
        if (!Object.hasOwn(tag.attrs, name)) tag.attrs[name] = given;
      }
      at += 1;
      tags.push(tag);
      if (tag.name === 'script' || tag.name === 'style') {
        const close = `</${tag.name}`;
        let end = lower.indexOf(close, at);
        while (end >= 0 && !/[\s/>]/.test(html[end + close.length] ?? '')) end = lower.indexOf(close, end + 1);
        if (end < 0) throw new Error(`${tag.name} without an end tag`);
        tag.body = html.slice(at, end);
        at = end; // the end tag is read next, like any other
      }
    }
  }
  return tags;
}
