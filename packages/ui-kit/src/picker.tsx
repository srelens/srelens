import { createContext, useContext, useEffect, useRef, useState, type ReactNode } from "react";
import { Popover } from "radix-ui";
import { Command, useCommandState } from "cmdk";
import { cx } from "./cx";
import { OptionCheck } from "./OptionCheck";
import { usePortalContainer } from "./portal";
import { filled } from "./slot";

export interface ComboboxOption {
  value: string;
  label?: string;
}

/** What an option is called. The label is optional because most values read fine on their own. */
export function optionLabel(option: ComboboxOption): string {
  return option.label ?? option.value;
}

/** Where in a name the search text was found, best first. cmdk orders rows by these. */
const AT_START = 1;
const AT_WORD = 0.8;
const INSIDE = 0.6;
/** Below every match, so that Enter takes an option before the text as typed. */
const AS_TYPED = 0.1;

/** The value of the row that takes the text as typed. No option is a control character. */
const CUSTOM = "\u0000";

/** A letter, a digit, or an accent stored after its letter — anything a word is made of. */
const WORD_CHAR = /^[\p{L}\p{N}\p{M}]$/u;

/**
 * The character that ends just before `at`, read whole: a letter outside the
 * basic plane takes two UTF-16 units, and half of one is not a letter.
 */
function charBefore(text: string, at: number): string {
  const unit = text.charCodeAt(at - 1);
  const whole = unit >= 0xdc00 && unit <= 0xdfff && at >= 2 ? text.codePointAt(at - 2)! : unit;
  return String.fromCodePoint(whole > 0xffff ? whole : unit);
}

/** The best place `needle` occurs in `text`, or 0 when it does not occur at all. */
function placeIn(text: string, needle: string): number {
  let best = 0;
  for (let at = text.indexOf(needle); at !== -1; at = text.indexOf(needle, at + 1)) {
    if (at === 0) return AT_START;
    best = Math.max(best, WORD_CHAR.test(charBefore(text, at)) ? INSIDE : AT_WORD);
  }
  return best;
}

/**
 * Whether a row survives the search box, and how well it matched.
 *
 * A row is kept when its value or its label contains what was typed, ignoring
 * case. cmdk's own filter is fuzzy — it keeps any row the typed letters can be
 * picked out of in order, however far apart — which is right for a command
 * palette and wrong for a list of names: "test" kept `kafka-system`, and the
 * names that really did say test were lost among the ones that did not.
 *
 * The score only orders what is kept: a name that starts with the text, then
 * one where it starts a word (`team-test`), then one where it falls inside a
 * word (`contest`). (#844)
 */
export function pickerFilter(value: string, search: string, keywords?: string[]): number {
  const needle = search.trim().toLowerCase();
  if (needle === "") return AT_START;
  if (value === CUSTOM) return AS_TYPED;
  let best = 0;
  for (const text of [value, ...(keywords ?? [])]) {
    best = Math.max(best, placeIn(text.toLowerCase(), needle));
  }
  return best;
}

/** Highlights the row with this value: the one Enter takes. */
const Highlight = createContext<(value: string) => void>(() => {});

/** cmdk's root, with its highlight within reach of the rows. Gone, and so reset, when the popover closes. */
function PickerCommand({ children }: { children: ReactNode }) {
  const [row, setRow] = useState("");
  return (
    <Highlight.Provider value={setRow}>
      <Command filter={pickerFilter} value={row} onValueChange={setRow}>{children}</Command>
    </Highlight.Provider>
  );
}

/** Above a dialog's layer (z-50), for a picker opened from inside one. */
const DIALOG_PICKER_Z = 55;

export interface PickerProps {
  /** Under the search box, above the list — tabs between two kinds of row. */
  header?: ReactNode;
  /** What an empty list says; "No results" unless the caller knows better. */
  empty?: ReactNode;
  /** Told when the popover opens or closes. */
  onOpenChange?: (open: boolean) => void;
  /** A row under the list, ruled off from it — counts and list-wide actions. */
  footer?: ReactNode;
  /** What the trigger says about the current state — a value, a count, a stand-in. */
  summary: string;
  ariaLabel?: string;
  /** Form-field state, when the picker is a field: announced like an input's. */
  ariaInvalid?: boolean;
  ariaRequired?: boolean;
  ariaDescribedBy?: string;
  searchPlaceholder?: string;
  className?: string;
  /** The rows, given a way to close the popover — which single-select wants and multi-select does not. */
  children: (close: () => void) => ReactNode;
}

/**
 * The shell both pickers are built out of: a trigger that summarises the
 * current state, and a popover holding a search box over a bounded, scrolling
 * list.
 *
 * `Combobox` and `MultiSelect` are the same control with a different answer to
 * one question — what a row click does. Everything else is identical, and in
 * the classic app it was identical by copy: two files with the same trigger
 * markup, the same popover, the same command list, drifting independently. It
 * lives here once instead, and the two components are left holding only what
 * actually differs between them: the summary, the rows, and whether choosing
 * closes.
 *
 * Radix's Popover and cmdk's Command do the work, for the same reason
 * `ConfirmDialog` leans on Radix's Dialog — positioning against a trigger that
 * may be near a viewport edge, dismissing on an outside click, moving focus to
 * the search box and back to the trigger, and arrow-key navigation over a
 * filtered list are each a library-sized problem, and all four are already
 * solved. What is ours is the seam: which classes it wears, and the render prop
 * below. (#318)
 *
 * Inside a portal scope — one tab of a window that holds several — the popover
 * mounts into the tab's own node rather than the document body, so it is hidden
 * with the tab. A portal escapes the `hidden` attribute an inactive tab wears,
 * so a list opened in one tab used to stay on screen over the next one,
 * anchored to a trigger that had gone with the tab. Nothing else changes: it is
 * already non-modal, already dismisses on an outside interaction, and the
 * search box holds a filter rather than anything the reader would mind losing.
 * Outside a scope nothing changes at all. (#357)
 */
export function Picker({ summary, ariaLabel, ariaInvalid, ariaRequired, ariaDescribedBy, searchPlaceholder = "Search…", className, footer, header, empty, onOpenChange, children }: PickerProps) {
  const [open, setOpenState] = useState(false);
  // Opened from inside a dialog, the list has to stand above that dialog: a
  // popover sits below a dialog's layer (45 to its 50), which is right for
  // one opened from the page, and drew one opened from a dialog behind the
  // dialog it came from — open, and unreachable. Read when it opens.
  const trigger = useRef<HTMLButtonElement>(null);
  const [inDialog, setInDialog] = useState(false);
  const setOpen = (next: boolean) => {
    if (next) setInDialog(trigger.current?.closest('[role="dialog"]') != null);
    setOpenState(next);
    onOpenChange?.(next);
  };
  const container = usePortalContainer();

  return (
    <Popover.Root open={open} onOpenChange={setOpen}>
      <Popover.Trigger asChild>
        {/* Explicitly a button: these stand in toolbars, a toolbar can stand in
            a form, and a button without a type submits it. Radix supplies
            aria-expanded, aria-controls and data-state; the combobox role is
            ours, because a popover full of options is not the generic dialog
            Radix assumes. */}
        <button ref={trigger} type="button" role="combobox" aria-label={ariaLabel} aria-invalid={ariaInvalid || undefined} aria-required={ariaRequired || undefined} aria-describedby={ariaDescribedBy} className={cx("btn justify-between", className)} style={{ borderColor: "var(--control-line)" }}>
          <span className="min-w-0 truncate">{summary}</span>
          {/* Inline rather than an icon-set import: the kit takes no dependency
              on lucide, and these are the only two glyphs it needs. */}
          <svg width="12" height="12" viewBox="0 0 24 24" fill="none" aria-hidden="true" className="shrink-0 opacity-60">
            <path d="m7 15 5 5 5-5M7 9l5-5 5 5" stroke="currentColor" strokeWidth="2" strokeLinecap="round" />
          </svg>
        </button>
      </Popover.Trigger>
      <Popover.Portal container={container}>
        <Popover.Content
          align="start"
          sideOffset={4}
          className="popover w-[268px]"
          // `.popover` is written for a panel that places itself: `position:
          // fixed`. Radix already fixes and translates a wrapper around this
          // content, and a fixed child leaves that wrapper zero-sized — which
          // is the box the collision logic measures, so the panel would flip
          // and shift against nothing. Relative rather than static keeps the
          // stylesheet's z-index doing its job.
          style={{ position: "relative", ...(inDialog ? { zIndex: DIALOG_PICKER_Z } : {}) }}
        >
          <PickerCommand>
            <div className="rule-b flex items-center gap-1.5 px-2 py-1.5">
              <svg width="12" height="12" viewBox="0 0 24 24" fill="none" aria-hidden="true" className="shrink-0 text-faint">
                <circle cx="11" cy="11" r="7" stroke="currentColor" strokeWidth="2" />
                <path d="m20 20-3.6-3.6" stroke="currentColor" strokeWidth="2" strokeLinecap="round" />
              </svg>
              <Command.Input
                placeholder={searchPlaceholder}
                className="w-full bg-transparent text-[0.8125rem] outline-none placeholder:text-faint"
              />
            </div>
            {filled(header) && <div className="rule-b px-2 py-1.5">{header}</div>}
            {/* Capped and scrolling: the whole reason to reach for this over a
                plain select is that the option set is too long to show. */}
            <Command.List className="scroll max-h-[240px]">
              <Command.Empty className="px-3 py-4 text-center text-[0.75rem] text-faint">{empty ?? "No results"}</Command.Empty>
              {children(() => setOpen(false))}
            </Command.List>
            {filled(footer) && (
              // Ruled off above rather than below: it belongs to the list, and
              // the rule is what stops it reading as one more option.
              <div className="rule-t flex flex-wrap items-center gap-1.5 px-2 py-1.5">{footer}</div>
            )}
          </PickerCommand>
        </Popover.Content>
      </Popover.Portal>
    </Popover.Root>
  );
}

/**
 * Rows under a heading — a picker that offers two kinds of thing, such as
 * namespace collections above namespaces. A search that leaves a group no
 * rows hides its heading with them.
 */
export function PickerGroup({ heading, children }: { heading: string; children: ReactNode }) {
  return (
    <Command.Group heading={heading} className="picker-group">
      {children}
    </Command.Group>
  );
}

export interface PickerRowProps {
  /**
   * `check` for a list where one option wins, `box` for one where each is
   * independent. The design draws the two differently because they mean
   * different things, and a check mark on a multi-select reads as "this is the
   * one" rather than "this is on". (#328)
   */
  mark?: "check" | "box";
  /**
   * Pinned to the row's end — a count, or an action on the option.
   *
   * An interactive one is a control inside a `role="option"`, which ARIA would
   * rather it were not. It sits inside the row anyway because cmdk hides
   * filtered rows by hiding the item, and a sibling would stay behind when its
   * option was filtered away. The row carries an explicit `aria-label` so at
   * least the option's own name stays clean. (#328)
   */
  trailing?: ReactNode;
  /** Identifies the row to cmdk's filter, and must be unique within the list. */
  value: string;
  label: string;
  checked: boolean;
  onSelect: () => void;
}

/** One row: a check that holds its column whether or not it is showing, and a label. */
export function PickerRow({ value, label, checked, onSelect, mark = "check", trailing }: PickerRowProps) {
  return (
    <Command.Item
      value={value}
      // The row is found by what it says as well as by its value, so an option
      // whose label bears no resemblance to its value is still searchable.
      keywords={[label]}
      onSelect={onSelect}
      // Named explicitly, because the name is otherwise computed from
      // everything inside the row — so a trailing count or action would be read
      // out as part of the option ("alpha only", "Everything 3").
      aria-label={label}
      data-on={checked}
      // cmdk owns `aria-selected` on these rows and uses it for the highlight
      // that follows the pointer and the arrow keys, so it cannot also carry
      // the chosen state. `aria-checked` is free, and is what a row with a
      // check mark on it means.
      aria-checked={checked}
      // `.ns-row` is the design's row inside a popover, and `data-on` is how it
      // marks the live one. The extra rule is for cmdk's highlight, which
      // follows the pointer and the arrow keys alike — so the keyboard gets the
      // same feedback the mouse does, which a plain `:hover` cannot give it.
      className="ns-row data-[selected=true]:bg-[var(--field)]"
    >
      {mark === "box" ? (
        <span
          data-box
          aria-hidden="true"
          className="flex h-3.5 w-3.5 shrink-0 items-center justify-center rounded-[3px] border"
          style={{
            borderColor: checked ? "var(--accent)" : "var(--rule-strong)",
            background: checked ? "var(--accent)" : "transparent",
          }}
        >
          {checked && (
            <svg width="10" height="10" viewBox="0 0 24 24" fill="none">
              <path
                d="M20 6 9 17l-5-5"
                stroke="var(--accent-ink)"
                strokeWidth="3"
                strokeLinecap="round"
                strokeLinejoin="round"
              />
            </svg>
          )}
        </span>
      ) : (
        <OptionCheck checked={checked} />
      )}
      <span className="flex-1 truncate">{label}</span>
      {filled(trailing) && trailing}
    </Command.Item>
  );
}

/**
 * The row that takes what was typed as the value, when it is not an option's.
 * `label` names the row, or answers null for text that cannot be one.
 */
export function PickerCustomRow({ taken, label, onSelect }: {
  /** Whether an option already carries this value. */
  taken: (typed: string) => boolean;
  label: (typed: string) => string | null;
  onSelect: (typed: string) => void;
}) {
  const typed = useCommandState((state) => state.search).trim();
  const said = typed === "" || taken(typed) ? null : label(typed);
  // cmdk highlights the first row before it has drawn one that is new, so when
  // this is the only row it would leave Enter with nothing to take.
  const highlight = useContext(Highlight);
  const alone = useCommandState((state) => !state.value && state.filtered.count === 1);
  useEffect(() => {
    if (said !== null && alone) highlight(CUSTOM);
  }, [said, alone, highlight]);
  if (said === null) return null;
  return <PickerRow value={CUSTOM} label={said} checked={false} onSelect={() => onSelect(typed)} />;
}
