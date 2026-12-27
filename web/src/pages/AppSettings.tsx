import { BackToAgents } from '../components/ui.tsx'
import { PALETTES, type PaletteId, usePalette } from '../palette.ts'

/** What the operator sets for the app in this browser, and not for one agent. */
export function AppSettings() {
  const [chosen, choose] = usePalette()
  return (
    <div className="column">
      <title>App settings - AI agent manager</title>
      <BackToAgents />
      <h1 className="mb-6 text-2xl font-semibold lg:pr-10">App settings</h1>
      <fieldset>
        <legend className="text-lg font-semibold">Palette</legend>
        <p className="mt-1 text-sm text-muted">
          Kept in this browser. Other browsers and devices have their own.
        </p>
        <div className="mt-4 grid grid-cols-2 gap-3 sm:grid-cols-3 xl:grid-cols-4">
          <Choice
            name="Automatic"
            hint="Follows your system"
            previews={['sage', 'forest']}
            checked={!chosen}
            onChoose={() => choose()}
          />
          {PALETTES.map(({ id, name, dark }) => (
            <Choice
              key={id}
              name={name}
              hint={dark ? 'Dark' : 'Light'}
              previews={[id]}
              checked={chosen === id}
              onChoose={() => choose(id)}
            />
          ))}
        </div>
      </fieldset>
    </div>
  )
}

function Choice({
  name,
  hint,
  previews,
  checked,
  onChoose,
}: {
  name: string
  hint: string
  previews: PaletteId[]
  checked: boolean
  onChoose: () => void
}) {
  return (
    <label className="block cursor-pointer rounded-lg border border-control bg-panel p-2 hover:border-accent has-checked:border-accent has-checked:bg-accent-soft has-checked:ring-1 has-checked:ring-accent has-focus-visible:outline-2 forced-colors:has-checked:border-4 has-focus-visible:outline-offset-2 has-focus-visible:outline-accent">
      <input
        type="radio"
        name="palette"
        className="sr-only"
        checked={checked}
        onChange={onChoose}
      />
      <span aria-hidden className="flex h-20 overflow-hidden rounded-md border border-line">
        {previews.map((palette) => (
          <Preview key={palette} palette={palette} />
        ))}
      </span>
      <span className="mt-2 block px-1 font-medium">{name}</span>
      <span className="block px-1 text-sm text-muted">{hint}</span>
    </label>
  )
}

/** A small page in a palette: a heading, a line of text, an entry that is chosen and a button. */
function Preview({ palette }: { palette: PaletteId }) {
  return (
    <span data-palette={palette} className="flex flex-1 flex-col justify-between bg-page p-2">
      <span className="h-2 w-2/5 rounded-full bg-ink" />
      <span className="h-1.5 w-3/5 rounded-full bg-muted" />
      <span className="flex gap-1.5">
        <span className="h-4 flex-1 rounded-sm bg-accent-soft" />
        <span className="h-4 w-1/3 rounded-sm bg-accent" />
      </span>
    </span>
  )
}
