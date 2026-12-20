// The website's pages. Every score and list comes from the server's /api; this only
// draws it. Text from TMDB or Letterboxd always goes in as text, never as HTML.
"use strict";

// ---- Building blocks ---------------------------------------------------------------

/** An element with attributes (`onclick` and the like are listeners) and children. */
function h(tag, attrs = {}, ...children) {
  const element = document.createElement(tag);
  for (const [name, value] of Object.entries(attrs)) {
    if (value === false || value == null) continue;
    if (name.startsWith("on")) element.addEventListener(name.slice(2), value);
    else if (name === "value" || name === "checked") element[name] = value;
    else element.setAttribute(name, value === true ? "" : value);
  }
  element.append(...children.flat(Infinity).filter((child) => child != null && child !== false));
  return element;
}

const button = (text, onclick, attrs = {}) => h("button", { type: "button", onclick, ...attrs }, text);
const link = (text, href) => h("a", { href, target: "_blank", rel: "noopener noreferrer" }, text);
const soft = (...text) => h("p", { class: "soft" }, ...text);
const busy = (text) => h("p", { class: "busy soft" }, text);

/** A labelled dropdown of [value, text] pairs. */
function select(label, options, value, onchange) {
  return h(
    "select",
    { "aria-label": label, onchange: (event) => onchange(event.target.value) },
    options.map(([option, text]) => h("option", { value: option, selected: option === value }, text)),
  );
}

async function api(path, { body, text, ...options } = {}) {
  const changes = options.method === "POST";
  let response;
  try {
    response = await fetch(`/api/${path}`, {
      ...options,
      headers: changes ? { "X-Movie-Match": "1", "Content-Type": text == null ? "application/json" : "text/plain" } : {},
      body: changes ? (text ?? JSON.stringify(body ?? {})) : undefined,
    });
  } catch {
    throw new Error("Couldn't reach the Movie Match server. Check your connection and that it's running.");
  }
  if (response.status === 401) {
    // Signed out here or elsewhere: a fresh page asks to sign in, and keeps nothing.
    location.reload();
    return new Promise(() => {});
  }
  const answer = await response.json().catch(() => null);
  if (!response.ok) throw new Error(answer?.error ?? `The server answered with an error (${response.status}).`);
  return answer;
}

const query = (values) =>
  new URLSearchParams(Object.entries(values).filter(([, value]) => value !== "" && value != null && value !== false));

/** Sends a change, says what it did, and shows the result. Returns whether it worked. */
async function change(path, options = {}) {
  try {
    const { message } = await api(path, { method: "POST", ...options });
    if (message) notify(message);
    await refresh();
    return true;
  } catch (error) {
    notify(error.message, true);
    return false;
  }
}

// ---- Wording, the same as the desktop app's -------------------------------------------

const rating = (value) => (Number.isInteger(value) ? String(value) : value.toFixed(1));
const signed = (value) => (value < 0 ? "−" : "+") + Math.abs(value).toFixed(1);
const percent = (share) => `${Math.round(share * 100)}%`;
const year = (date) => date.slice(0, 4) || "unknown year";
const titled = ({ title, year }) => (year ? `${title} (${year})` : title);
const plural = (count, one) => `${count} ${one}${count === 1 ? "" : "s"}`;
const roles = { director: "director", writer: "writer", cast: "actor" };

function month(text) {
  const date = new Date(`${text}-01T12:00:00`);
  return Number.isNaN(date.getTime()) ? text : date.toLocaleDateString("en", { month: "long", year: "numeric" });
}

function released(film) {
  if (!film.release_date) return "Release date unknown";
  const date = new Date(`${film.release_date}T12:00:00`);
  if (Number.isNaN(date.getTime())) return film.release_date;
  return date.toLocaleDateString("en", { day: "numeric", month: "short", year: "numeric" });
}

function shorten(text, most = 240) {
  if (text.length <= most) return text;
  const cut = text.slice(0, most);
  return `${cut.slice(0, cut.lastIndexOf(" ") > 0 ? cut.lastIndexOf(" ") : most)}…`;
}

function stageText(stage) {
  if (stage === "ratings") return "Matching your ratings to TMDB…";
  if (stage === "scoring") return "Scoring…";
  if (stage?.track_records) {
    return `Looking up ${stage.track_records.people.toLocaleString("en")} cast and crew's earlier films…`;
  }
  return "Listing upcoming and recent movies…";
}

const reasonsText = (reasons) => reasons.map(([label, value]) => `${label} ${signed(value)}`).join(", ");
const shiftTotal = (shift) => shift.average + shift.features;

function audienceText({ score, shift }) {
  const reasons = reasonsText(shift.reasons);
  return `Audience ${score.toFixed(1)}, ${signed(shiftTotal(shift))} for you${reasons && `: ${reasons}`}`;
}

function trackRecordText({ people, nudge }) {
  if (people.length === 0) return null;
  const text = people
    .map((person, i) => {
      const role = roles[person.role];
      return i === 0
        ? `${role[0].toUpperCase()}${role.slice(1)} ${person.name}'s earlier films average ${person.record.toFixed(1)}`
        : `${role} ${person.name}'s ${person.record.toFixed(1)}`;
    })
    .join("; ");
  return `${text} (${signed(nudge)})`;
}

// ---- Parts of a film -----------------------------------------------------------------

const UNUSUAL =
  "Little you've rated is like this film, so the similar-movies part says less than usual. Treat the score as a rough guess.";

function chips({ basis, unusual, breakdown }) {
  const votes = (breakdown.audience?.votes ?? 0).toLocaleString("en");
  const [text, meaning] = {
    estimate: [
      "Estimate",
      "No or very few audience ratings yet: predicted from the movies you've rated and its cast and crew's earlier films",
    ],
    early_audience: [
      `Early audience · ${votes} votes`,
      "Partly from its first audience ratings, partly estimated",
    ],
    audience: [
      `Based on ${votes} audience ratings`,
      "Mostly its audience score, adjusted for how you usually differ from the audience",
    ],
  }[basis];
  return h(
    "p",
    { class: "row" },
    h("span", { class: "chip", title: meaning }, text),
    unusual && h("span", { class: "chip unusual", title: UNUSUAL }, "Not your usual kind of film"),
  );
}

function score(value) {
  const level = value >= 75 ? "good" : value >= 60 ? "fair" : "";
  return h(
    "strong",
    { class: `score ${level}`, title: "Your predicted rating × 10" },
    String(value),
  );
}

function poster(film) {
  return film.poster
    ? h("img", { class: "poster", src: film.poster, alt: "", loading: "lazy", width: 88, height: 132 })
    : h("div", { class: "poster none" }, "No poster");
}

/** What's known of each film's trailer and services, by id, while it's showing. */
const watching = new Map();

/** The button for a film's trailer and services, and the place they show. */
function watchControls(film) {
  const place = h("div", { class: "watch", hidden: true });
  const toggle = button("Trailer & where to watch", () => {
    if (watching.delete(film.id)) return draw();
    const entry = {};
    watching.set(film.id, entry);
    draw();
    api(`watch/${film.id}?${query({ title: film.title, release_date: film.release_date })}`)
      .then((answer) => (entry.answer = answer))
      .catch((error) => (entry.error = error.message))
      .finally(draw);
  }, { class: "small", "aria-expanded": "false" });
  function draw() {
    const entry = watching.get(film.id);
    toggle.setAttribute("aria-expanded", String(Boolean(entry)));
    place.hidden = !entry;
    if (entry) place.replaceChildren(...watchDetails(entry));
  }
  draw();
  return [toggle, place];
}

function watchDetails({ answer, error }) {
  if (error) return [h("p", { class: "error" }, error)];
  if (!answer) return [busy("Looking up the trailer and services…")];
  const trailer = answer.trailer
    ? h("p", {}, h("b", {}, "Trailer: "), link(answer.trailer.name || "Watch on YouTube", answer.trailer.url))
    : h(
        "p",
        {},
        "No trailer on TMDB yet. ",
        answer.trailer_search && link("Search YouTube", answer.trailer_search),
      );
  if (answer.services.length === 0) {
    return [trailer, h("p", {}, `No streaming, rental or purchase listed in ${answer.region} yet.`)];
  }
  return [
    trailer,
    ...answer.services.map(([how, names]) => h("p", {}, h("b", {}, `${how}: `), names.join(", "))),
    // TMDB's terms require crediting JustWatch for this data.
    soft(
      `Services in ${answer.region}, from `,
      link("JustWatch", "https://www.justwatch.com"),
      " · ",
      link("Links on TMDB", answer.page),
    ),
  ];
}

function ticket(card, hidden) {
  const { film, breakdown, basis } = card;
  const [toggle, place] = watchControls(film);
  const trackRecord = basis !== "audience" && breakdown.track_record && trackRecordText(breakdown.track_record);
  const like = card.closest_liked;
  const unlike = card.closest_disliked;
  const because = card.reasons.length > 0 ? `: ${card.reasons.join(", ")}` : "";
  return h(
    "li",
    { class: "ticket" },
    poster(film),
    h(
      "div",
      { class: "details" },
      h("h2", {}, film.title, " ", h("span", {}, released(film))),
      chips(card),
      basis !== "estimate" && breakdown.audience && h("p", {}, audienceText(breakdown.audience)),
      like && h("p", {}, `Like ${like[0]} (you rated ${rating(like[1])}/10)${because}`),
      trackRecord && h("p", {}, trackRecord),
      unlike && h("p", { class: "down" }, `But resembles ${unlike[0]}, which you rated ${rating(unlike[1])}/10`),
      film.overview && soft(shorten(film.overview)),
      h(
        "div",
        { class: "row" },
        button("Why this score?", () => (location.hash = `#film/${film.id}`), { class: "small" }),
        toggle,
        button(
          hidden ? "Bring back" : "Not interested",
          async (event) => {
            event.target.disabled = true;
            const worked = await change("interest", { body: { id: film.id, interested: hidden } });
            if (!worked) event.target.disabled = false;
            else if (hidden) notify(`"${film.title}" is back in your lists.`);
            else notify(`Hid "${film.title}". Tick "Show not interested" above the list to bring it back.`);
          },
          { class: "small" },
        ),
      ),
      place,
    ),
    h("div", { class: "stub" }, score(card.score), h("span", {}, `#${card.place}`)),
  );
}

// ---- Upcoming and Recent ----------------------------------------------------------------

const freshFilter = () => ({
  title: "",
  genre: "",
  month: "",
  min_score: "",
  hide_unusual: false,
  not_interested: false,
});
const listViews = {
  upcoming: { filter: freshFilter(), sort: "best_match", limit: "20" },
  recent: { filter: freshFilter(), sort: "best_match", limit: "20" },
};
const LIST_SORTS = [
  ["best_match", "Best match"],
  ["earliest_release", "Earliest release"],
  ["latest_release", "Latest release"],
  ["title", "Title"],
];
const LIST_LIMITS = [
  ["20", "Top 20"],
  ["50", "Top 50"],
  ["", "All"],
];

function listPage(which) {
  const view = listViews[which];
  const heading = h("h1");
  const about = soft();
  const controls = h("div");
  const films = h("div", { class: "stack" });
  const reload = button("Reload", () => change("rank", { body: { refresh: false } }), {
    title: "Rank again, reusing downloaded data",
  });
  const download = button("Re-download", () => change("rank", { body: { refresh: true } }), {
    title: "Fetch fresh movie lists and details from TMDB",
  });
  // Kept between loads, so typing in the title filter isn't interrupted.
  const title = h("input", {
    type: "search",
    placeholder: "Filter by title",
    "aria-label": "Filter by title",
    value: view.filter.title,
    oninput: later(() => set("title", title.value)),
  });
  const least = h("input", {
    type: "number",
    min: 0,
    max: 100,
    placeholder: "0",
    value: view.filter.min_score,
    oninput: later(() => set("min_score", least.value && String(Math.min(100, Math.max(0, Math.round(least.value)))))),
  });
  const menus = h("div", { class: "row" });
  const filters = h(
    "details",
    { open: matchMedia("(min-width: 46.01rem)").matches },
    h("summary", {}, "Filter and sort"),
    h("div", { class: "row" }, title, h("label", {}, "Score from", least), menus),
  );

  function set(name, value) {
    view.filter[name] = value;
    load();
  }

  const load = latest(async (current) => {
    const { ratings, ranking, settings, job } = state;
    heading.textContent =
      which === "recent"
        ? `Recent releases (the last ${plural(settings.recent_months, "month")}), ranked for you`
        : "Upcoming releases, ranked for you";
    reload.disabled = download.disabled = Boolean(job) || !ratings;
    if (!ratings) {
      controls.replaceChildren();
      about.textContent = "";
      return films.replaceChildren(firstImport());
    }
    if (!ranking) {
      controls.replaceChildren();
      about.textContent = "";
      return films.replaceChildren(
        job
          ? busy(`${stageText(job.stage)} The first run can take a few minutes; later runs are quick.`)
          : h("p", {}, "Nothing ranked yet. Press Reload to rank your lists."),
      );
    }
    const answer = await api(`lists/${which}?${query({ ...view.filter, sort: view.sort, limit: view.limit })}`);
    if (!current() || !answer) return;
    about.textContent =
      `Based on ${plural(ratings.total, "rated movie")} (${ratings.liked} liked, ${ratings.disliked} disliked) · ` +
      `${answer.total} ${which} releases, ${which === "recent" ? "released before today" : "out today or later"}. ` +
      "Scores are your predicted rating × 10.";
    const filter = view.filter;
    const genres = answer.genres.map(([id, name]) => [String(id), name]);
    if (filter.genre && !genres.some(([id]) => id === filter.genre)) genres.push([filter.genre, "No longer listed"]);
    const controlsShown = [
      select("Genre", [["", "Any genre"], ...genres], filter.genre, (value) => set("genre", value)),
      select(
        "Release month",
        [["", "Any month"], ...[...new Set([...answer.months, ...(filter.month ? [filter.month] : [])])].map((m) => [m, month(m)])],
        filter.month,
        (value) => set("month", value),
      ),
      h(
        "label",
        { title: "Leaves out films unlike anything you've rated, whose scores are rougher" },
        h("input", { type: "checkbox", checked: filter.hide_unusual, onchange: (e) => set("hide_unusual", e.target.checked) }),
        "Hide unusual",
      ),
      (answer.hidden > 0 || filter.not_interested) &&
        h(
          "label",
          { title: "Shows only the films you've hidden, to bring any back" },
          h("input", {
            type: "checkbox",
            checked: filter.not_interested,
            onchange: (e) => set("not_interested", e.target.checked),
          }),
          `Show not interested (${answer.hidden})`,
        ),
      select("Sort by", LIST_SORTS, view.sort, (value) => {
        view.sort = value;
        load();
      }),
      select("How many", LIST_LIMITS, view.limit, (value) => {
        view.limit = value;
        load();
      }),
      Object.values(filter).some(Boolean) &&
        button("Clear filters", () => {
          view.filter = freshFilter();
          title.value = least.value = "";
          load();
        }),
    ];
    menus.replaceChildren(...controlsShown.filter(Boolean));
    if (!filters.isConnected) controls.replaceChildren(filters);
    films.replaceChildren(
      answer.films.length > 0
        ? h("ol", { class: "tickets" }, answer.films.map((card) => ticket(card, filter.not_interested)))
        : h("p", {}, answer.total ? `No ${which} movies match these filters.` : `No ${which} releases found.`),
    );
  });

  return {
    node: h("div", { class: "stack" }, heading, h("div", { class: "row" }, reload, download), about, controls, films),
    load,
  };
}

/** What to do before there are any ratings. */
function firstImport() {
  return h(
    "div",
    { class: "panel" },
    h("h2", {}, "Start with your ratings"),
    h(
      "p",
      {},
      "Movie Match predicts your scores from films you've rated. On Letterboxd, open ",
      link("Settings → Data", "https://letterboxd.com/settings/data/"),
      ", export your data, and choose the ratings.csv inside.",
    ),
    soft("Coming from the desktop app? Choose its ratings.json instead, which keeps the matches you've fixed."),
    h("div", { class: "row" }, button("Import ratings…", chooseFile)),
  );
}

// ---- Search any movie, and one film's score ---------------------------------------------

const searching = { text: "", films: null };

function searchPage(id) {
  const results = h("div");
  const film = h("div", { class: "stack" });
  const both = h("div", { class: "searching" }, results, film);
  const input = h("input", { type: "search", placeholder: "e.g. Dune", "aria-label": "Film title", value: searching.text });
  const go = h("button", {}, "Search");
  const form = h(
    "form",
    {
      class: "row",
      onsubmit: async (event) => {
        event.preventDefault();
        if (!input.value.trim()) return;
        searching.text = input.value;
        go.disabled = true;
        results.replaceChildren(busy("Searching TMDB…"));
        try {
          searching.films = await api(`search?${query({ q: input.value })}`);
        } catch (error) {
          notify(error.message, true);
        }
        go.disabled = false;
        drawResults();
      },
    },
    input,
    go,
  );

  function drawResults() {
    const films = searching.films;
    both.classList.toggle("both", Boolean(films && id));
    if (!films) return results.replaceChildren();
    results.replaceChildren(
      films.length === 0
        ? h("p", {}, "No TMDB movies match that search.")
        : h(
            "ul",
            { class: "results" },
            films.map((found) =>
              h(
                "li",
                {},
                h(
                  "a",
                  { href: `#film/${found.id}`, "aria-current": found.id === id && "true" },
                  `${found.title} (${year(found.release_date)})`,
                ),
              ),
            ),
          ),
    );
  }

  const load = latest(async (current) => {
    if (!state.ratings) return both.replaceChildren(firstImport());
    if (!film.parentNode) both.replaceChildren(results, film);
    if (!id) return;
    if (!film.hasChildNodes()) film.replaceChildren(busy("Working it out…"));
    try {
      const answer = await api(`explain/${id}`);
      if (current()) film.replaceChildren(...explanation(answer));
    } catch (error) {
      if (current()) film.replaceChildren(h("p", { class: "error" }, error.message));
    }
  });
  drawResults();
  return {
    node: h(
      "div",
      { class: "stack" },
      h("h1", {}, "Search any movie"),
      soft("Search TMDB for any movie, then pick one to see how it would score for you."),
      form,
      both,
    ),
    load,
  };
}

function explanation({ film, your_rating: yours, basis, unusual, explanation: found }) {
  const { breakdown, neighbours } = found;
  const [toggle, place] = watchControls(film);
  return [
    h(
      "article",
      { class: "ticket" },
      poster(film),
      h(
        "div",
        { class: "details" },
        h("h2", {}, film.title, " ", h("span", {}, released(film))),
        h("p", {}, `Predicted rating ${found.predicted_rating.toFixed(1)}/10`),
        yours != null && h("p", {}, h("b", {}, `You rated it ${rating(yours)}/10`)),
        yours != null && soft("The prediction leaves your rating out, as if you hadn't seen it."),
        film.overview && soft(film.overview),
        h("div", { class: "row" }, toggle),
        place,
      ),
      h("div", { class: "stub" }, score(found.score)),
    ),
    h(
      "section",
      { class: "panel" },
      h("h2", {}, "How the score was predicted"),
      chips({ basis, unusual, breakdown }),
      breakdownDetails(breakdown),
      unusual && soft(UNUSUAL),
    ),
    h(
      "section",
      { class: "panel" },
      h("h2", {}, "Similarity rating"),
      neighbours.length === 0
        ? h(
            "p",
            {},
            "Nothing you've rated is similar, so the similarity rating is your overall average " +
              `(${found.mean_rating.toFixed(1)}/10).`,
          )
        : [
            h(
              "p",
              {},
              `Your ratings of the ${neighbours.length} movies below average ${found.neighbour_rating.toFixed(1)}/10, ` +
                "with closer movies counting far more: weight = (similarity / closest similarity)².",
            ),
            h(
              "p",
              {},
              `Your overall average (${found.mean_rating.toFixed(1)}/10) makes up ${percent(found.overall_share)} of ` +
                "the similarity rating; it counts more when few movies are similar.",
            ),
          ],
    ),
    h(
      "section",
      { class: "panel" },
      h("h2", {}, "Most similar movies you've rated"),
      neighbours.length === 0
        ? h("p", {}, "None share any features with this movie.")
        : h(
            "ol",
            {},
            neighbours.map((n) =>
              h(
                "li",
                {},
                h("b", {}, n.title),
                ` you rated ${rating(n.rating)}/10 `,
                h("span", { class: "soft" }, `similarity ${n.similarity.toFixed(3)} · weight ${n.weight.toFixed(2)}`),
                n.shared.length > 0 && soft(`Shares ${n.shared.join(", ")}`),
              ),
            ),
          ),
    ),
  ];
}

/** The score's parts: the released formula, the unreleased one, and their blend. */
function breakdownDetails(breakdown) {
  const { audience, track_record: record, audience_share: share } = breakdown;
  const similar = 1 - share;
  const bar = document.createElementNS("http://www.w3.org/2000/svg", "svg");
  const part = document.createElementNS("http://www.w3.org/2000/svg", "rect");
  part.setAttribute("width", percent(share));
  part.setAttribute("height", "100%");
  bar.append(part);
  const reasons = audience && reasonsText(audience.shift.reasons);
  return [
    h("div", { class: "share", "aria-hidden": "true" }, bar),
    h("p", {}, `${percent(share)} audience · ${percent(similar)} your similar movies`),
    audience && [
      h("h3", {}, "From the audience"),
      h("p", {}, `TMDB audience ${audience.score.toFixed(1)}/10 from ${audience.votes.toLocaleString("en")} votes`),
      h(
        "p",
        {},
        `${signed(shiftTotal(audience.shift))} for you: you usually rate ${signed(audience.shift.average)} vs the ` +
          `audience${reasons && `; ${reasons}`}`,
      ),
      h("p", {}, `= ${audience.rating.toFixed(1)}`),
    ],
    h("h3", {}, "From your similar movies"),
    h(
      "p",
      {},
      `Similarity rating ${breakdown.similarity.toFixed(1)}/10 from ${breakdown.neighbours} movies you've rated (below)`,
    ),
    record
      ? [
          h(
            "p",
            {},
            `${signed(record.nudge)} for its cast and crew: their earlier films average ${record.estimate.toFixed(1)}, ` +
              `a typical film ${record.typical.toFixed(1)}`,
          ),
          record.people.length > 0 &&
            h(
              "ul",
              { class: "soft" },
              record.people.map((person) =>
                h(
                  "li",
                  {},
                  `${roles[person.role]} ${person.name}: ${person.record.toFixed(1)} over ` +
                    plural(person.films, "earlier film"),
                ),
              ),
            ),
        ]
      : soft("No track record: its cast and crew have no earlier films"),
    h("p", {}, `= ${breakdown.unreleased.toFixed(1)}`),
    audience &&
      h(
        "p",
        {},
        `Blended by votes: ${percent(share)} × ${audience.rating.toFixed(1)} + ${percent(similar)} × ` +
          `${breakdown.unreleased.toFixed(1)} = ${breakdown.rating.toFixed(1)}`,
      ),
  ].flat(Infinity).filter(Boolean);
}

// ---- My ratings ---------------------------------------------------------------------------

const ratingsView = { title: "", group: "all", sort: "listed" };
const RATING_SORTS = [
  ["listed", "File order"],
  ["highest", "Highest rated"],
  ["lowest", "Lowest rated"],
  ["title", "Title"],
  ["newest", "Newest film"],
];

function ratingsPage() {
  const about = h("p");
  const changes = h("div");
  const count = soft();
  const rows = h("div");
  const body = h("div", { class: "stack" });
  const title = h("input", {
    type: "search",
    placeholder: "Filter by title",
    "aria-label": "Filter by title",
    value: ratingsView.title,
    oninput: later(() => {
      ratingsView.title = title.value;
      load();
    }),
  });
  const group = h("span");
  const sort = select("Sort by", RATING_SORTS, ratingsView.sort, (value) => {
    ratingsView.sort = value;
    load();
  });
  const sync = button("Sync recent ratings", () => change("sync"), {
    title: "Adds or updates your latest Letterboxd ratings (your most recent diary entries)",
  });
  // A match being fixed, kept through reloads until it's saved or cancelled.
  let editing = null;

  const load = latest(async (current) => {
    const { ratings, ranking, settings, syncing } = state;
    if (!ratings) return body.replaceChildren(firstImport());
    if (!rows.parentNode) body.replaceChildren(...parts);
    const liked = `${rating(ratings.liked_from)}+`;
    const disliked = `${rating(ratings.disliked_up_to)} or less`;
    about.textContent =
      `${plural(ratings.total, "rating")} from ${ratings.source}: ${ratings.liked} liked (${liked}), ` +
      `${ratings.between} in between, ${ratings.disliked} disliked (${disliked}).`;
    group.replaceChildren(
      select(
        "Show",
        [
          ["all", "All ratings"],
          ["liked", `Liked (${liked})`],
          ["between", "In between"],
          ["disliked", `Disliked (${disliked})`],
          ["unmatched", "Not matched"],
        ],
        ratingsView.group,
        (value) => {
          ratingsView.group = value;
          load();
        },
      ),
    );
    sync.hidden = !settings.letterboxd_username;
    sync.disabled = syncing;
    changes.replaceChildren(...(state.resync ? [resyncPanel(state.resync)] : []));
    const found = await api(`ratings?${query(ratingsView)}`);
    // Redrawing would lose what's typed, so an open edit waits for its own answer.
    if (!current() || editing) return;
    count.textContent = found.length < ratings.total ? `${found.length} of ${ratings.total} shown` : "";
    rows.replaceChildren(
      found.length > 0
        ? h("ul", { class: "ratings" }, found.map((row) => ratingRow(row, Boolean(ranking))))
        : h("p", {}, "No ratings match these filters."),
    );
  });

  function ratingRow(row, ranked) {
    const matched = row.tmdb_id
      ? link(
          row.matched ? `${row.matched[0]} (${year(row.matched[1])})` : `TMDB #${row.tmdb_id}`,
          `https://www.themoviedb.org/movie/${row.tmdb_id}`,
        )
      : h("span", { class: ranked ? "error" : "soft" }, ranked ? "Not found on TMDB" : "Not matched yet");
    const item = h("li");
    const fix = button("Fix", () => edit(), { class: "small", "aria-label": `Fix the match for ${titled(row)}` });
    item.append(
      h("span", {}, titled(row)),
      h("b", {}, `${rating(row.rating)}/10`),
      h("span", { class: "match" }, matched),
      fix,
    );

    function edit() {
      editing?.cancel();
      const input = h("input", {
        type: "text",
        placeholder: "themoviedb.org/movie/… link or id",
        "aria-label": `TMDB link or id for ${titled(row)}`,
      });
      const save = async (link) => {
        const { row: at, title, year } = row;
        for (const control of form.elements) control.disabled = true;
        // Closed first, so the reload that follows can redraw the rows.
        const mine = editing;
        editing = null;
        if (await change("match", { body: { row: at, title, year, link } })) return;
        editing = mine;
        for (const control of form.elements) control.disabled = false;
      };
      const form = h(
        "form",
        {
          class: "row",
          onsubmit: (event) => {
            event.preventDefault();
            if (input.value.trim()) save(input.value);
          },
        },
        input,
        h("button", { class: "small" }, "Save"),
        row.tmdb_id &&
          button("Clear", () => save(null), {
            class: "small",
            title: "Forget this match and look the movie up by title again",
          }),
        button("Cancel", () => {
          editing.cancel();
          load();
        }, { class: "small" }),
      );
      editing = {
        cancel() {
          form.remove();
          fix.hidden = false;
          editing = null;
        },
      };
      fix.hidden = true;
      item.append(form);
      input.focus();
    }
    return item;
  }

  const parts = [
    about,
    h(
      "div",
      { class: "row" },
      button("Re-sync from Letterboxd…", chooseFile, {
        title: "Choose a newer ratings.csv: shows what changed and how your lists moved",
      }),
      sync,
      link("Letterboxd export page", "https://letterboxd.com/settings/data/"),
    ),
    soft(
      "Wrong or missing match? Press Fix and paste the link from the movie's themoviedb.org page, " +
        "or Clear to look it up by title again.",
    ),
    changes,
    h("div", { class: "row" }, title, group, sort),
    count,
    rows,
  ];
  return { node: h("div", { class: "stack" }, h("h1", {}, "My ratings"), body), load };
}

const MOST_SHOWN = 10;

/** At most `MOST_SHOWN` of `items` as a list, saying how many more there are. */
function firstFew(items, draw) {
  const more = items.length - MOST_SHOWN;
  return [h("ul", {}, items.slice(0, MOST_SHOWN).map(draw)), more > 0 && soft(`and ${more} more`)];
}

function resyncPanel({ summary, changes, upcoming, recent, waiting }) {
  const changed = (entry) => {
    const { before, after } = entry;
    if (before == null) return h("li", {}, `New: ${titled(entry)}, ${rating(after)}/10`);
    if (after == null) return h("li", {}, `Removed: ${titled(entry)}, was ${rating(before)}/10`);
    return h("li", {}, `Re-rated: ${titled(entry)}, ${rating(before)} → ${rating(after)}`);
  };
  const moved = ({ title, before, after }) => {
    if (!before) return h("li", {}, `Joined: ${title} at #${after[0]}, ${after[1]}`);
    if (!after) return h("li", { class: "soft" }, `Left: ${title}, was #${before[0]}, ${before[1]}`);
    const points = after[1] - before[1];
    return h(
      "li",
      { class: points > 0 ? "up" : "down" },
      `${points > 0 ? "▲ +" : "▼ −"}${Math.abs(points)} ${title}: ${before[1]} → ${after[1]} (#${before[0]} → #${after[0]})`,
    );
  };
  const moves = (name, list) => [
    h("h3", {}, name),
    list.length > 0 ? firstFew(list, moved) : soft("No scores changed."),
  ];
  let lists;
  if (upcoming) {
    lists = [
      moves("Upcoming", upcoming),
      moves("Recent", recent),
      soft("Films can also join or leave a list because the release lists changed since the last ranking."),
    ];
  } else if (!waiting) {
    lists = soft("There was no finished ranking before this re-sync, so there's nothing to compare your lists against.");
  } else {
    lists = state.job
      ? busy("Re-ranking to see how your lists moved…")
      : soft("Your lists will be compared once they're ranked again.");
  }
  return h(
    "section",
    { class: "panel" },
    h("h2", {}, "What changed in your last re-sync"),
    h("p", {}, `${summary[0].toUpperCase()}${summary.slice(1)}.`),
    firstFew(changes, changed),
    lists,
    h("div", { class: "row" }, button("Dismiss", () => change("resync/dismiss"), { class: "small" })),
  );
}

// ---- Landing page --------------------------------------------------------------------------

/** How long the gliding strip takes to pass one film, in seconds. */
const GLIDE = 6;

/** The logo's colours, as style.css names them. */
const RAINBOW = ["red", "orange", "yellow", "green", "blue", "indigo", "violet"];

/**
 * A strip of films just out and coming soon, with their scores, or question marks for anyone without a ranking yet.
 * It glides along by itself until they take over, round and round. Hidden if there are no films.
 */
function inCinemas() {
  const now = new Date();
  const today = [now.getFullYear(), now.getMonth() + 1, now.getDate()].map((n) => String(n).padStart(2, "0")).join("-");
  const card = (film, i) => {
    const scored = film?.score != null;
    const parts = [
      film
        ? h("img", { class: "poster", src: film.poster, alt: "", width: 342, height: 513 })
        : h("div", { class: "poster" }),
      h(
        "div",
        { class: "torn" },
        scored ? score(film.score) : h("span", { class: "score unknown" }, "?"),
        h("h3", {}, film ? film.title : "\u00a0"),
        film && soft(film.release_date <= today ? "Out now" : released(film)),
      ),
    ];
    // A visitor's scores can't be explained without an account.
    const linked = scored && me;
    const ticket = h("li", {}, linked ? h("a", { href: `#film/${film.id}`, draggable: "false" }, parts) : parts);
    ticket.style.setProperty("--accent", `var(--${RAINBOW[i % RAINBOW.length]})`);
    return ticket;
  };
  // Holds the space while they load, so the page doesn't jump.
  const films = h("ol", { "aria-busy": "true" }, Array.from({ length: 6 }, (_, i) => card(null, i)));
  const strip = h("div", { class: "strip" }, films);

  // The films are there twice, so that going back by one set's width can't be seen.
  let count = 0;
  const apart = (a, b) => (films.children[b]?.offsetLeft ?? 0) - films.children[a].offsetLeft;

  /** Leaves the strip where it has glided to, for the visitor to scroll. */
  function stop() {
    if (!section.classList.contains("gliding")) return;
    const at = strip.getBoundingClientRect().left - films.getBoundingClientRect().left;
    section.classList.remove("gliding");
    strip.scrollLeft = at;
  }

  /** Moves by most of what's showing, `way` being 1 for later films and -1 for earlier ones. */
  function turn(way) {
    stop();
    const step = apart(0, 1);
    const far = step * Math.max(1, Math.floor(strip.clientWidth / step) - 1);
    const round = apart(0, count);
    if (way > 0 && strip.scrollLeft >= round) strip.scrollLeft -= round;
    if (way < 0 && strip.scrollLeft < far) strip.scrollLeft += round;
    const still = matchMedia("(prefers-reduced-motion: reduce)").matches;
    strip.scrollBy({ left: way * far, behavior: still ? "auto" : "smooth" });
  }

  const arrow = (text, label, way) => button(text, () => turn(way), { class: "small", "aria-label": label });
  const arrows = h("div", { class: "row arrows" }, arrow("←", "Earlier films", -1), arrow("→", "Later films", 1));
  const heading = h("h2");
  const about = soft();
  const section = h("section", { class: "stack" }, h("div", { class: "row" }, heading, arrows), strip, about);
  for (const taken of ["pointerdown", "focusin"]) strip.addEventListener(taken, stop);
  // Not for scrolling down the page past it.
  strip.addEventListener("wheel", (event) => (event.shiftKey || Math.abs(event.deltaX) > Math.abs(event.deltaY)) && stop(), {
    passive: true,
  });
  // Once a visitor has their scores, a list still on its way is old news.
  let previewed = false;
  const load = latest(async (current) => {
    const ranked = Boolean(state?.ranking);
    heading.textContent = ranked
      ? "Out now and coming soon, scored for you"
      : "Out now and coming soon. Which ones are for you?";
    about.textContent = ranked
      ? `Your best matches, scored out of 100 from your ${plural(state.ratings.total, "rating")}. Choose one to see why.`
      : state?.ratings
        ? "Once your films are ranked, each question mark becomes your own score."
        : me
          ? "Add your ratings, and each question mark becomes your own score."
          : "Type your Letterboxd username above, and each question mark becomes your own score.";
    // The page is fine without them.
    const found = await api(ranked ? "in-cinemas/scored" : "in-cinemas").catch(() => []);
    if (current() && !previewed) draw(found);
  });

  /** A visitor's scores from Letterboxd (see `previewForm`). */
  function preview({ username, ratings, films }) {
    previewed = true;
    heading.textContent = `Out now and coming soon, scored for ${username}`;
    about.textContent =
      `${username}'s best matches, scored out of 100 from ${plural(ratings, "recent Letterboxd rating")}. ` +
      "With an account, import your whole history for scores that know you better, and see why each film scored what it did.";
    draw(films);
  }

  function draw(found) {
    section.hidden = found.length === 0;
    section.classList.remove("gliding");
    films.removeAttribute("aria-busy");
    films.replaceChildren(...found.map(card));
    strip.scrollLeft = 0;
    arrows.hidden = strip.scrollWidth <= strip.clientWidth;
    if (arrows.hidden) return;
    const again = found.map(card);
    for (const copy of again) {
      copy.setAttribute("aria-hidden", "true");
      copy.querySelector("a")?.setAttribute("tabindex", "-1");
    }
    count = found.length;
    films.append(...again);
    films.style.animationDuration = `${count * GLIDE}s`;
    section.classList.add("gliding");
  }
  return { node: section, load, preview };
}

/** For visitors: scores from their recent Letterboxd ratings, shown in `strip`, with no account needed. */
function previewForm(strip) {
  const [row, input] = field("letterboxd", "Try it with your Letterboxd username", "Your profile must be public. No account needed.", {
    autocomplete: "off",
    autocapitalize: "none",
    spellcheck: "false",
    maxlength: 100,
    placeholder: "username",
  });
  const waiting = busy("Reading your ratings and scoring the films. This can take a minute…");
  waiting.hidden = true;
  const form = accountForm([row, waiting], "Score films for me", async () => {
    waiting.hidden = false;
    try {
      const found = await api("preview", { method: "POST", body: { username: input.value } });
      strip.preview(found);
      strip.node.scrollIntoView({ behavior: matchMedia("(prefers-reduced-motion: reduce)").matches ? "auto" : "smooth" });
    } finally {
      waiting.hidden = true;
    }
  });
  form.classList.add("try");
  return form;
}

/** The homepage: the same for everyone, except that whoever is signed in has their scores and their own buttons. */
function homePage() {
  const go = (text, hash) => button(text, () => (location.hash = hash));
  const first = () =>
    me ? go("See your upcoming list", "#upcoming") : go("Create an account", "#sign-up");
  const second = () => (me ? go("Recent releases", "#recent") : go("Sign in", "#sign-in"));
  const opening = h("div");
  const end = h("div", { class: "row" });
  const strip = inCinemas();
  const step = (title, text) => h("li", {}, h("h2", {}, title), h("p", {}, text));
  const fact = (title, text) => h("li", {}, h("h3", {}, title), soft(text));
  const node = h(
    "div",
    { class: "landing" },
    h(
      "section",
      { class: "opening" },
      h("h1", {}, "Upcoming films, ranked for ", h("em", {}, "your taste")),
      h(
        "div",
        { class: "stack" },
        h(
          "p",
          {},
          "Movie Match learns from the films you've rated. It scores new and upcoming releases out of 100 for you, " +
            "and tells you why.",
        ),
        opening,
      ),
    ),
    strip.node,
    h(
      "ol",
      { class: "steps" },
      step("Bring your ratings", "Export your data from Letterboxd and import its ratings.csv. It takes a couple of minutes."),
      step("Get your lists", "Films coming out and films just released, with the ones you're likeliest to enjoy first."),
      step("See why", "Each score comes with its reasons: films you've rated that it's like, its cast and crew, and its audience."),
    ),
    h(
      "ul",
      { class: "facts" },
      fact("Keeps up with you", "Add your Letterboxd username, and new ratings are picked up every day."),
      fact("Scores any film", "Look up an older film to see how much you'd probably like it."),
      fact("Trailers and where to watch", "See which services have a film in your country."),
      fact("Yours to delete", "Your account, ratings and settings can be deleted for good at any time."),
    ),
    end,
  );
  const load = () => {
    const unrated = me && !state.ratings;
    const buttons = h("div", { class: "row" }, first(), second());
    opening.replaceChildren(unrated ? firstImport() : me ? buttons : h("div", { class: "stack" }, previewForm(strip), buttons));
    end.replaceChildren(...(unrated ? [] : [first()]));
    strip.load();
  };
  return { node, load };
}

// ---- Accounts ------------------------------------------------------------------------------

/** Who is signed in: `{ id, name, owner, email, codes }`, `codes` if signing in takes one by email. */
let me = null;

const PASSWORD_HINT = "At least 10 characters. A few random words work well.";

/** A labelled text box, as [row, input]. */
function field(id, label, hint, attrs = {}) {
  const input = h("input", { id, name: id, required: true, "aria-describedby": hint && `${id}-hint`, ...attrs });
  return [h("div", { class: "field" }, h("label", { for: id }, label), input, hint && h("p", { class: "soft", id: `${id}-hint` }, hint)), input];
}

const nameField = () =>
  field("username", "Username", null, { autocomplete: "username", autocapitalize: "none", spellcheck: "false", maxlength: 30 });
const emailField = (label, hint) => field("email", label, hint, { type: "email", autocomplete: "email", maxlength: 254 });
const passwordField = (label = "Password") =>
  field("current-password", label, null, { type: "password", autocomplete: "current-password", maxlength: 128 });
const newPasswordField = (label = "Password") =>
  field("new-password", label, PASSWORD_HINT, { type: "password", autocomplete: "new-password", minlength: 10, maxlength: 128 });

/** A form that runs `send` once at a time and shows what goes wrong under its fields. */
function accountForm(fields, text, send, extra) {
  const wrong = h("p", { class: "error", role: "alert", hidden: true });
  const go = h("button", {}, text);
  return h(
    "form",
    {
      class: "stack",
      onsubmit: async (event) => {
        event.preventDefault();
        go.disabled = true;
        wrong.hidden = true;
        try {
          await send();
        } catch (error) {
          wrong.textContent = error.message;
          wrong.hidden = false;
        }
        go.disabled = false;
      },
    },
    fields,
    wrong,
    h("div", { class: "row" }, go, extra),
  );
}

/** Starts over as whoever is signed in now, with nothing left of anyone before. */
function startOver() {
  history.replaceState(null, "", "/");
  location.reload();
}

/**
 * The form for a code just sent by email, as `sent` by the server. `resend` asks for another, `done` runs once
 * one was right, and `isReset` is for choosing a new password with it.
 */
function codeForm(sent, { text, resend, done, isReset, back }) {
  const [codeRow, code] = field("code", "Code from the email", null, {
    inputmode: "numeric",
    autocomplete: "one-time-code",
    maxlength: 12,
  });
  const [passwordRow, password] = newPasswordField("New password");
  const send = async () => {
    const body = { token: sent.token, code: code.value, password: isReset ? password.value : undefined };
    await api("code", { method: "POST", body });
    await done();
  };
  const again = async () => {
    try {
      sent = await resend();
      code.value = "";
      code.focus();
      notify("Sent another code. Only the newest one works.");
    } catch (error) {
      notify(error.message, true);
    }
  };
  return accountForm([codeRow, isReset && passwordRow], text, send, [button("Send another", again), back]);
}

/** Signing in, or up if `isNew`. The first account is always a new one. */
function signInPage({ first, codes }, isNew) {
  const page = h("div");
  function put(...panel) {
    page.replaceChildren(h("div", { class: "panel stack signing" }, ...panel));
    page.querySelector("input").focus();
  }
  const back = () => button("Back", () => draw());

  /** Shows what's left of signing in after `path` was sent `body`, which `sent` answered. */
  function next(path, body, sent) {
    if (sent.next === "email") return askEmail(path, body);
    if (sent.next !== "code") return startOver();
    put(
      h("h1", {}, "Check your email"),
      soft(`We sent a code to ${sent.sent_to}. It works for 10 minutes. If it isn't there, look in spam.`),
      codeForm(sent, { text: "Continue", resend: () => api(path, { method: "POST", body }), done: startOver, back: back() }),
    );
  }

  function askEmail(path, body) {
    const [row, email] = emailField("Email address");
    const send = async () => {
      const withEmail = { ...body, email: email.value };
      next(path, withEmail, await api(path, { method: "POST", body: withEmail }));
    };
    put(
      h("h1", {}, "Add your email address"),
      soft("Signing in now takes a code sent by email, so a stolen password isn't enough. Yours has no address yet."),
      accountForm([row], "Send code", send, back()),
    );
  }

  function forgot() {
    const [row, name] = nameField();
    const send = async () => {
      const ask = () => api("forgot", { method: "POST", body: { name: name.value } });
      const sent = await ask();
      put(
        h("h1", {}, "Choose a new password"),
        soft(
          `If ${name.value.trim()} is an account with an email address, we sent a code there. It works for 10 ` +
            "minutes. If none comes, the owner of this site can send you a link instead. A new password signs you out " +
            "on your other devices.",
        ),
        codeForm(sent, { text: "Save and sign in", resend: ask, done: startOver, isReset: true, back: back() }),
      );
    };
    put(
      h("h1", {}, "Forgot your password?"),
      soft("We'll email you a code to choose a new one."),
      accountForm([row], "Send code", send, back()),
      soft("Can't get at your email any more? The owner of this site can send you a link instead."),
    );
  }

  function draw() {
    const [nameRow, name] = nameField();
    const [emailRow, email] = emailField("Email address", "You'll get a code there when you sign in.");
    const asksEmail = isNew && codes;
    const [passwordRow, password] = isNew ? newPasswordField() : passwordField();
    const [setupRow, setup] = field(
      "setup",
      "Setup code",
      "Shows that the server is yours. It's in the server's log, at the end.",
      { autocomplete: "off", autocapitalize: "none", spellcheck: "false", maxlength: 30 },
    );
    const send = async () => {
      const body = {
        name: name.value,
        password: password.value,
        email: asksEmail ? email.value : undefined,
        setup: first ? setup.value : undefined,
      };
      const path = isNew ? "sign-up" : "sign-in";
      next(path, body, await api(path, { method: "POST", body }));
    };
    const other =
      !first &&
      button(isNew ? "I have an account" : "Create an account", () => (location.hash = isNew ? "#sign-in" : "#sign-up"));
    put(
      h("h1", {}, first ? "Set up Movie Match" : isNew ? "Create an account" : "Sign in to Movie Match"),
      soft(
        first
          ? "The first account is the owner's: it looks after the others, and gets any ratings already on this server."
          : "Rates upcoming films by how well they match the ones you like.",
      ),
      accountForm([first && setupRow, nameRow, asksEmail && emailRow, passwordRow], isNew ? "Create account" : "Sign in", send, other),
      isNew &&
        soft(
          `This server keeps your username, ${codes ? "email address, " : ""}ratings and settings, and your ` +
            "Letterboxd username if you add one." +
            (first ? "" : " You can delete them all at any time under Settings."),
        ),
      !isNew &&
        (codes
          ? h("div", { class: "row" }, button("Forgot your password?", forgot))
          : soft("Forgot your password? The owner of this site can send you a link to choose a new one.")),
    );
  }
  draw();
  return page;
}

const resetCode = () => location.hash.match(/^#reset\/(\w+)$/)?.[1];

function resetPage(code) {
  const [row, password] = newPasswordField("New password");
  const send = async () => {
    const { message } = await api("reset", { method: "POST", body: { code, password: password.value } });
    history.replaceState(null, "", "/#sign-in");
    await start();
    notify(message);
  };
  return h(
    "div",
    { class: "panel stack signing" },
    h("h1", {}, "Choose a new password"),
    soft("This signs you out on your other devices."),
    accountForm([row], "Save", send),
  );
}

/** Changing the address sign-in codes go to. */
function changeEmail() {
  const box = h("div", { class: "stack" });
  const [emailRow, email] = emailField("New email address");
  const [passwordRow, password] = field("email-password", "Your password", null, {
    type: "password",
    autocomplete: "current-password",
    maxlength: 128,
  });
  const ask = () => api("account/email", { method: "POST", body: { email: email.value, password: password.value } });
  const send = async () => {
    const sent = await ask();
    const done = async () => {
      await start();
      show();
      notify("Email address saved. Your sign-in codes go there now.");
    };
    box.replaceChildren(soft(`We sent a code to ${email.value.trim()}.`), codeForm(sent, { text: "Save", resend: ask, done }));
    box.querySelector("input").focus();
  };
  box.append(accountForm([emailRow, passwordRow], "Send code", send));
  return h("details", {}, h("summary", {}, me.email ? "Change email address" : "Add an email address"), box);
}

function accountPanels() {
  const [currentRow, current] = passwordField("Current password");
  const [nextRow, next] = newPasswordField("New password");
  const changePassword = accountForm([currentRow, nextRow], "Change password", async () => {
    const body = { current: current.value, new: next.value };
    const { message } = await api("account/password", { method: "POST", body });
    current.value = next.value = "";
    notify(message);
  });
  const signOut = async () => {
    try {
      await api("sign-out", { method: "POST" });
      startOver();
    } catch (error) {
      notify(error.message, true);
    }
  };
  return [
    h(
      "section",
      { class: "panel stack" },
      h("h2", {}, "Your account"),
      h("div", { class: "row" }, h("p", {}, "Signed in as ", h("b", {}, me.name)), button("Sign out", signOut)),
      me.codes && soft(me.email ? `Your sign-in codes go to ${me.email}.` : "You'll be asked for an email address when you next sign in."),
      h("details", {}, h("summary", {}, "Change password"), changePassword),
      me.codes && changeEmail(),
      !me.owner && deleteMine(),
    ),
    me.owner && everyone(),
  ];
}

function deleteMine() {
  const [row, password] = field("delete-password", "Your password", null, {
    type: "password",
    autocomplete: "current-password",
    maxlength: 128,
  });
  const send = async () => {
    await api("account/delete", { method: "POST", body: { password: password.value } });
    startOver();
  };
  return h(
    "details",
    {},
    h("summary", {}, "Delete account"),
    soft("Deletes your account, ratings and settings from this server for good."),
    accountForm([row], "Delete my account", send),
  );
}

/** Everyone's accounts, for the owner. */
function everyone() {
  const list = h("ul", { class: "accounts" });
  const link = h("div", { hidden: true, class: "stack" });
  async function draw() {
    const accounts = await api("accounts");
    list.replaceChildren(...accounts.map(row));
  }
  function row({ id, name, owner, idle_days: idle }) {
    const used = idle === 0 ? "used today" : `last used ${plural(idle, "day")} ago`;
    const makeLink = async () => {
      const answer = await api(`accounts/${id}/reset`, { method: "POST" });
      const url = new URL(answer.link, location.origin).href;
      link.hidden = false;
      link.replaceChildren(
        h("label", { for: "reset-link" }, `Send ${name} this link. It works once, until tomorrow.`),
        h("input", { id: "reset-link", readonly: true, value: url, onfocus: (event) => event.target.select() }),
      );
      link.lastChild.focus();
    };
    const remove = async () => {
      if (!confirm(`Delete ${name}'s account, ratings and settings for good?`)) return;
      const { message } = await api(`accounts/${id}/delete`, { method: "POST" });
      notify(message);
      await draw();
    };
    const run = (act) => () => act().catch((error) => notify(error.message, true));
    return h(
      "li",
      { class: "row" },
      h("span", {}, h("b", {}, name), " ", h("span", { class: "soft" }, owner ? "owner" : used)),
      !owner && button("Password link", run(makeLink), { class: "small", "aria-label": `Password link for ${name}` }),
      !owner && button("Delete", run(remove), { class: "small", "aria-label": `Delete ${name}` }),
    );
  }
  draw().catch((error) => notify(error.message, true));
  return h(
    "section",
    { class: "panel stack" },
    h("h2", {}, "Everyone's accounts"),
    soft(
      me.codes
        ? "If someone can't get at their email any more, send them a link to choose a new password and address."
        : "If someone forgets their password, send them a link to choose a new one.",
    ),
    list,
    link,
  );
}

// ---- Settings ------------------------------------------------------------------------------

function settingsPage() {
  const saved = state.settings;
  const inputs = {};
  const setting = (name, label, hint, attrs) => {
    inputs[name] = h("input", { id: name, name, value: String(saved[name]), ...attrs });
    return h("div", { class: "field" }, h("label", { for: name }, label), inputs[name], hint && soft(hint));
  };
  const number = (name, label, hint, min, max) =>
    setting(name, label, hint, { type: "number", required: true, min, max });
  const form = h(
    "form",
    {
      class: "stack",
      onsubmit: (event) => {
        event.preventDefault();
        const body = {};
        for (const [name, input] of Object.entries(inputs)) {
          body[name] = input.type === "number" ? Number(input.value) : input.value;
        }
        change("settings", { body });
      },
    },
    h(
      "section",
      { class: "panel" },
      h("h2", {}, "Letterboxd"),
      setting(
        "letterboxd_username",
        "Username or profile link",
        "Every day, your latest Letterboxd ratings are added. It reads your public profile feed (only your most " +
          "recent diary entries), so no password is needed. Import ratings.csv once for your full history.",
        { type: "text", autocomplete: "off", autocapitalize: "none", spellcheck: "false" },
      ),
    ),
    h(
      "section",
      { class: "panel" },
      h("h2", {}, "Ranking"),
      setting(
        "upcoming_region",
        "Country",
        "Two letters, such as US or GB. Upcoming shows only films in cinemas there (blank for every country), and " +
          "Where to watch shows its services (blank for US).",
        { type: "text", class: "code", maxlength: 2, autocomplete: "off" },
      ),
      number("upcoming_pages", "Pages of upcoming releases to rate", "20 movies each, 1 to 10.", 1, 10),
      number("recent_pages", "Pages of recent releases to rate per 3 months", "0 to 10.", 0, 10),
      number("recent_months", "Months back Recent reaches", "1 to 24.", 1, 24),
      number(
        "reference_pages",
        "Pages of popular movies",
        "Used to judge how rare each feature is, 0 to 20.",
        0,
        20,
      ),
    ),
    h("div", { class: "row" }, h("button", {}, "Save settings")),
  );
  return {
    node: h(
      "div",
      { class: "stack" },
      h("h1", {}, "Settings"),
      form,
      accountPanels(),
      me.owner &&
        h(
          "section",
          { class: "panel" },
          h("h2", {}, "Downloaded data"),
          soft("Film details from TMDB are kept on the server so later rankings are quick. Nobody's ratings are affected."),
          h("div", { class: "row" }, button("Clear downloaded data", () => change("clear"))),
        ),
    ),
    // Left alone while open, so what's typed isn't lost.
    load() {},
  };
}

// ---- Importing --------------------------------------------------------------------------------

const file = document.getElementById("file");
const chooseFile = () => file.click();

async function importFile(chosen) {
  if (!chosen || !me) return;
  const resync = Boolean(state?.ratings);
  let region = "";
  try {
    region = new Intl.Locale(navigator.language).region ?? "";
  } catch {
    // An unusual language setting: the country just stays blank.
  }
  const worked = await change(`import?${query({ name: chosen.name, region })}`, { text: await chosen.text() });
  if (worked) location.hash = resync ? "#ratings" : "#upcoming";
}

file.addEventListener("change", () => {
  importFile(file.files[0]);
  // So choosing the same file again counts as a change.
  file.value = "";
});
const draggingFile = (event) => event.dataTransfer?.types.includes("Files");
addEventListener("dragover", (event) => {
  if (!draggingFile(event)) return;
  event.preventDefault();
  document.body.classList.add("dropping");
});
addEventListener("dragleave", (event) => {
  if (!event.relatedTarget) document.body.classList.remove("dropping");
});
addEventListener("drop", (event) => {
  if (!draggingFile(event)) return;
  event.preventDefault();
  document.body.classList.remove("dropping");
  importFile(event.dataTransfer.files[0]);
});

// ---- The frame: state, notices and moving between pages -------------------------------------------

const main = document.getElementById("main");
const status = document.getElementById("status");
const notice = document.getElementById("notice");
let state = null;
let page = null;
let shownError = null;
let timer;
let noticedAt = 0;

function notify(text, isError = false) {
  noticedAt = Date.now();
  notice.hidden = false;
  notice.replaceChildren(
    h("span", { class: isError && "error" }, text),
    button("Close", () => (notice.hidden = true), { class: "small" }),
  );
}

/** Runs `load` so that only its latest call may draw, as `load(isCurrent)`. */
function latest(load) {
  let calls = 0;
  return async () => {
    const mine = ++calls;
    try {
      await load(() => mine === calls);
    } catch (error) {
      if (mine === calls) notify(error.message, true);
    }
  };
}

/** `act` once typing pauses. */
function later(act) {
  let waiting;
  return () => {
    clearTimeout(waiting);
    waiting = setTimeout(act, 250);
  };
}

/** Loads the server's state, and the page again if what it shows has changed. */
async function refresh() {
  clearTimeout(timer);
  try {
    const before = state;
    state = await api("state");
    const working = state.job ? stageText(state.job.stage) : state.syncing ? "Syncing your Letterboxd ratings…" : "";
    status.textContent = working;
    status.classList.toggle("busy", Boolean(working));
    if (state.error && state.error !== shownError) notify(state.error, true);
    else if (state.ranking?.unmatched && !before?.ranking && before?.job) {
      notify(
        `${plural(state.ranking.unmatched, "rating")} couldn't be found on TMDB. You can fix them under My ratings.`,
      );
    }
    shownError = state.error;
    const changed =
      before?.version !== state.version ||
      JSON.stringify(before?.job) !== JSON.stringify(state.job) ||
      before?.syncing !== state.syncing;
    if (!before) show();
    // An explained film only changes with the ratings and settings, not with each step.
    else if (changed && (page.steps || before.version !== state.version)) page.load();
  } catch (error) {
    status.textContent = "";
    status.classList.remove("busy");
    if (!state) main.replaceChildren(h("p", { class: "error" }, error.message), button("Try again", refresh));
    else notify(error.message, true);
  }
  timer = setTimeout(refresh, state?.job || state?.syncing ? 1500 : 60000);
}

const TABS = {
  home: "Home",
  upcoming: "Upcoming",
  recent: "Recent",
  search: "Search any movie",
  ratings: "My ratings",
  settings: "Settings",
};

function show() {
  if (!state) return;
  const [name, id] = location.hash.slice(1).split("/");
  const tab = name === "film" ? "search" : Object.hasOwn(TABS, name) ? name : "home";
  for (const anchor of document.querySelectorAll("nav a")) {
    if (anchor.hash === `#${tab}`) anchor.setAttribute("aria-current", "page");
    else anchor.removeAttribute("aria-current");
  }
  document.body.dataset.tab = tab;
  if (tab === "search") page = searchPage(name === "film" ? Number(id) : null);
  else if (tab === "ratings") page = ratingsPage();
  else if (tab === "settings") page = settingsPage();
  else if (tab === "home") page = homePage();
  else page = listPage(tab);
  page.steps = ["upcoming", "recent", "ratings"].includes(tab);
  document.title = `${TABS[tab]} · Movie Match`;
  main.replaceChildren(page.node);
  page.load();
}

addEventListener("hashchange", () => {
  if (location.hash === "#main") return;
  if (resetCode() || !me) return start();
  // Old news, unless it's about what opened this page, such as an import.
  if (Date.now() - noticedAt > 1000) notice.hidden = true;
  show();
  scrollTo(0, 0);
  main.focus({ preventScroll: true });
});
document.addEventListener("visibilitychange", () => {
  if (!document.hidden && me) refresh();
});

async function start() {
  clearTimeout(timer);
  try {
    const answer = await api("account");
    const code = resetCode();
    me = code || !answer.account ? null : { ...answer.account, email: answer.email, codes: answer.codes };
    document.querySelector("nav").hidden = !me;
    if (me) return await refresh();
    delete document.body.dataset.tab;
    // Anyone after a certain page has an account already.
    if (code) main.replaceChildren(resetPage(code));
    else if (answer.first) main.replaceChildren(signInPage(answer, true));
    else if (!location.hash) {
      const home = homePage();
      main.replaceChildren(home.node);
      home.load();
    } else main.replaceChildren(signInPage(answer, location.hash === "#sign-up"));
    scrollTo(0, 0);
    main.querySelector("input")?.focus();
  } catch (error) {
    main.replaceChildren(h("p", { class: "error" }, error.message), button("Try again", start));
  }
}
start();
