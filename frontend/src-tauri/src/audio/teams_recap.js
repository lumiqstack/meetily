(() => {
      // Where a read is waiting, for the log: the page's host and path with
      // ids masked and no query, whether Teams sees the window, and how many
      // frames the page has drawn.
      const frames = window.__meetilyFrames ||= (() => {
        const counter = { drawn: 0 };
        const tick = () => { counter.drawn += 1; requestAnimationFrame(tick); };
        requestAnimationFrame(tick);
        return counter;
      })();
      const waiting = (signs = []) => ({
        status: 'waiting',
        page: (location.host + location.pathname)
          .replace(/[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/gi, '{id}')
          .slice(0, 80),
        visibility: document.visibilityState,
        focused: document.hasFocus(),
        frames: frames.drawn,
        signs
      });
      const host = location.hostname.toLowerCase();
      if (!['teams.microsoft.com', 'teams.cloud.microsoft',
            'teams.microsoft.com.mcas.ms', 'teams.cloud.microsoft.mcas.ms'].includes(host)) {
        return waiting();
      }
      const text = el => (el?.innerText || el?.textContent || '').replace(/\s+/g, ' ').trim();
      const tabs = [...document.querySelectorAll('[role="tab"]')];
      const tab = tabs.find(el => /^ai summary$/i.test(text(el)));
      if (!tab) {
        const choices = [...document.querySelectorAll('a,button,[role="button"]')];
        const webChoice = choices.find(el =>
          /^(continue (on|in) (this|the) browser|use the web app( instead)?|open (in|on) (the )?web( app)?|continue in browser)$/i
            .test(text(el) || el.getAttribute('aria-label') || ''));
        if (webChoice) {
          webChoice.click();
          return { status: 'opening_web' };
        }
        const page = text(document.body).slice(0, 1200);
        if (/open (your|the) teams app|join (on|in) (the )?teams app|use the web app/i.test(page)) {
          return { status: 'launcher' };
        }
        // Sign-in can restore the last chat and lose the incoming deep link.
        // Never click that chat's Recap tab: it may be a different meeting.
        const names = tabs.map(text);
        const recapSelected = tabs.some(el => /^recap$/i.test(text(el)) &&
          el.getAttribute('aria-selected') === 'true');
        if (!recapSelected && names.some(s => /^chat$/i.test(s)) &&
            names.some(s => /^(shared|files|recap)$/i.test(s))) {
          return { status: 'signed_in_chat' };
        }
        // The recap's Share button shows Teams has opened the recap, before its
        // AI summary tab appears or when it has none.
        const share = [...document.querySelectorAll('[data-tid="recap-share-button"]')]
          .some(el => el.getClientRects().length > 0);
        if (share) return { status: 'recap_open', step: 'no AI summary tab' };
        // What Teams shows in the recap's place, for the log: the fixed labels
        // whose pattern fits. The page's own words never leave it.
        return waiting([
          ['no access', /(don.t|do not) have (access|permission)|request access/i],
          ['not available', /(isn.t|is not|aren.t|are not|no longer|not) available|expired|deleted|can.t find/i],
          ['error', /something went wrong|couldn.t (load|open)|try again/i],
          ['other organization', /(another|different|external|switch) (org|organi[sz]ation|tenant)/i],
          ['sign-in', /sign in|pick an account/i]
        ].filter(([, pattern]) => pattern.test(page)).map(([label]) => label)
          .concat(recapSelected ? ['recap tab'] : []));
      }
      // From here the recap is open: 'recap_open' until its notes can be read.
      if (tab.getAttribute('aria-selected') !== 'true') {
        tab.click();
        return { status: 'recap_open', step: 'opening the AI summary' };
      }

      const state = window.__meetilyRecapContent ||= {
        expanded: false, notes: [], tasks: [], last: '', stable: 0, taskScrolled: false,
        pane: null, deepest: 0, steps: 0, ends: 0, waits: 0, late: 0, gaps: 0
      };
      const visible = el => el.getClientRects().length > 0;
      const headingNodes = [...document.querySelectorAll('h1,h2,h3,h4,h5,h6,[role="heading"]')].filter(visible);
      const findHeading = pattern => headingNodes.find(el => pattern.test(text(el))) ||
        [...document.querySelectorAll('span,div,button')].filter(visible)
          .find(el => pattern.test(text(el)) &&
            ![...el.children].some(child => pattern.test(text(child))));
      const notesHeading = findHeading(/^meeting notes$/i);
      const tasksHeading = findHeading(/^follow[\s\u2010-\u2015-]*up tasks$/i);
      if (!notesHeading && !tasksHeading) return { status: 'recap_open', step: 'no notes in the AI summary' };
      const expand = [...document.querySelectorAll('button')]
        .find(el => visible(el) && /^expand all$/i.test(text(el)));
      if (expand && !state.expanded) {
        state.expanded = true;
        expand.click();
        return { status: 'recap_open', step: 'expanding the notes' };
      }
      const follows = (first, second) =>
        !!(first.compareDocumentPosition(second) & Node.DOCUMENT_POSITION_FOLLOWING);
      const controls = /^(copy|copy notes|copy link|edit|more options|expand|collapse|assign|unassigned|are these (?:tasks|notes) useful\??)$/i;
      const timestamp = /^\d{1,2}:\d{2}(?::\d{2})?$/;
      const inline = node => {
        if (node.nodeType === Node.TEXT_NODE)
          return node.textContent.replace(/([\\*_\[\]])/g, '\\$1');
        if (node.nodeType !== Node.ELEMENT_NODE) return '';
        if (node.matches('script,style,svg,input,[aria-hidden="true"]') ||
            (node.matches('button,a,[role="button"],sup,time') &&
              (controls.test(text(node)) || timestamp.test(text(node)) || /^\d+$/.test(text(node))))) return '';
        if (node.tagName === 'BR') return '\n';
        const value = [...node.childNodes].map(inline).join('');
        if (node.matches('strong,b')) return value.trim() ? '**' + value.trim() + '**' : '';
        if (node.matches('p,div')) return '\n' + value + '\n';
        return value;
      };
      const rowMarkdown = (row, tasks) => {
        const raw = inline(row).replace(/[ \t]+/g, ' ').trim();
        const child = /^\s*[.\u2022\u25e6]\s+/.test(raw) ||
          Number(row.getAttribute('aria-level') || 1) > 1;
        let value = raw.replace(/^\s*(?:[.\u2022\u25e6-]\s+)+/, '').trim();
        // Playback timestamps can also be plain sibling text after the note.
        // Keep times used inside actual sentences (for example "meet at 10:30").
        value = value.split('\n').filter(line => !timestamp.test(line.trim())).join('\n').trim();
        if (!value || controls.test(value) || /^[\d\s.\u2022\u25e6-]+$/.test(value)) return '';
        value = value.replace(/(\*\*[^*\n]+:\*\*)(?=\S)/g, '$1 ');
        // Some Teams rows render the topic in a styled span rather than <strong>.
        if (!value.startsWith('**')) {
          const subject = value.match(/^([^:\n]{1,160}):(?:\s+|(?=[^\d]))/);
          if (subject) value = '**' + subject[1].trim() + ':** ' + value.slice(subject[0].length);
        }
        const indent = !tasks && child ? '  ' : '';
        value = value.replace(/\n+/g, '\n' + indent + '  ');
        return indent + (tasks ? '- [ ] ' : '- ') + value;
      };
      const level = el => Number(el.getAttribute('aria-level') || el.tagName.match(/^H([1-6])$/)?.[1] || 2);
      const boundaryAfter = heading => headingNodes.find(el =>
        follows(heading, el) && level(el) <= level(heading));
      const sectionRows = (heading, before, tasks) => {
        if (!heading) return { rows: [], plain: '', reach: Infinity };
        const region = heading.closest('section,[role="region"],[role="tabpanel"]');
        const inside = el => visible(el) && (!region || region.contains(el)) &&
          follows(heading, el) && (!before || follows(el, before));
        let candidates = [...document.querySelectorAll('[role="row"],[role="listitem"],li,p')]
          .filter(inside);
        // A row may contain paragraphs/list items: emit the outer row only.
        candidates = candidates.filter(el => !candidates.some(parent => parent !== el && parent.contains(el)));
        if (!candidates.length) {
          // Task cards need not expose ARIA rows. Read leaf blocks only inside
          // the explicit tasks section, never the surrounding Teams chat.
          candidates = [...document.querySelectorAll('div')].filter(inside)
            .filter(el => text(el) && !el.querySelector('div,p,li,[role="row"],[role="listitem"]'));
        }
        const range = document.createRange();
        range.setStartAfter(heading);
        if (before) range.setEndBefore(before);
        else {
          range.setEndAfter(region || document.body.lastElementChild);
        }
        return { rows: candidates.map(el => rowMarkdown(el, tasks)).filter(Boolean),
          plain: range.cloneContents().textContent || '',
          // How far down the screen its rows reach.
          reach: Math.max(...[heading, ...candidates].map(el => el.getBoundingClientRect().bottom)) };
      };
      const afterNotes = tasksHeading || (notesHeading && boundaryAfter(notesHeading));
      const notes = sectionRows(notesHeading, afterNotes, false);
      const tasks = sectionRows(tasksHeading, tasksHeading && boundaryAfter(tasksHeading), true);
      const emptyTasks = /^(?:no (?:follow[\s\u2010-\u2015-]*up )?tasks(?: were)?(?: identified| found| generated)?|couldn't find any (?:follow-up )?tasks)[.!]?$/i.test(tasks.plain.trim());

      // Lazy sections may be below the viewport. Sweep the containing pane,
      // keeping already-read rows if Teams virtualizes them while scrolling.
      const scrolls = el => el.scrollHeight > el.clientHeight + 20 &&
        /auto|scroll/.test(getComputedStyle(el).overflowY);
      let pane = (notesHeading || tasksHeading).parentElement;
      while (pane && pane !== document.body && !scrolls(pane)) pane = pane.parentElement;
      if (pane === document.body) pane = null;
      if (pane !== state.pane) Object.assign(state, { pane, deepest: 0, ends: 0 });
      const step = pane && Math.max(200, pane.clientHeight * 0.75);
      const atEnd = () => pane.scrollTop + pane.clientHeight >= pane.scrollHeight - 4;
      // How far the sweep got, for the log.
      const at = status => ({
        status,
        sweep: {
          notes: state.notes.length, tasks: state.tasks.length, steps: state.steps, gaps: state.gaps,
          height: pane?.scrollHeight || 0, pane: pane?.clientHeight || 0
        }
      });
      for (const row of notes.rows) if (!state.notes.includes(row)) state.notes.push(row);
      if (!emptyTasks) for (const row of tasks.rows) if (!state.tasks.includes(row)) state.tasks.push(row);

      // Teams may draw a long list's notes as they come into view, and late. The
      // ones above the next view must be there before the pane moves on, give or
      // take a quarter of a pane where they end. Something else may stand in
      // their place, so it waits 3 polls at most, and gives up on two views
      // before it stops waiting, plus one for each wait that brought notes.
      if (pane && !state.taskScrolled) {
        const top = pane.getBoundingClientRect().top;
        const end = afterNotes ? afterNotes.getBoundingClientRect().top : Infinity;
        const needed = Math.min(top + step, end - pane.clientHeight / 4);
        if (needed > top && notes.reach < needed) {
          if (state.waits < 3 && state.gaps < 2 + state.late) {
            state.waits += 1;
            return at('collecting_recap');
          }
          state.gaps += 1;
        } else if (state.waits) state.late += 1;
        state.waits = 0;
      }

      // The pane's end counts when it is still there a poll later, with its rows
      // read, or the third time the sweep reaches it: a pane may jump back up
      // whenever Teams measures its rows again.
      if (pane && !(state.ends && atEnd()) && state.ends < 3) {
        pane.scrollTop += step;
        if (pane.scrollTop > state.deepest + 1) {
          Object.assign(state, { deepest: pane.scrollTop, steps: state.steps + 1, ends: 0 });
        }
        if (atEnd()) state.ends += 1;
        return at('collecting_recap');
      }
      if (tasksHeading && !state.taskScrolled) {
        state.taskScrolled = true;
        tasksHeading.scrollIntoView({ block: 'nearest' });
        return at('collecting_recap');
      }
      if (!tasksHeading || (!state.tasks.length && !emptyTasks)) return at('waiting_tasks');
      if (!state.notes.length && !state.tasks.length) {
        return { status: 'recap_open', step: 'no notes in the AI summary' };
      }
      const snapshot = JSON.stringify([state.notes, state.tasks]);
      state.stable = snapshot === state.last ? state.stable + 1 : 0;
      state.last = snapshot;
      if (state.stable < 2) return at('collecting_recap');
      return { ...at('ready'), notes: state.notes, tasks: state.tasks };
    })()
