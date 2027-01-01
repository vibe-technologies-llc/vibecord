'use strict'
const $ = selector => document.querySelector(selector)
const send = (op, data = {}) => window.chrome.webview.postMessage({ op, ...data })
const linux = new Set([
  'always-trust', 'better-gif-picker', 'bypass-pin-prompt', 'code-block-button', 'fix-discord',
  'no-call-disconnect', 'no-middle-click-paste', 'no-rpc', 'open-in-app', 'replace-google-search'
])
const descriptions = {
  'platform-indicators': 'Show the devices and status of recent message authors here. Windows uses the messages setting for this list.',
  'no-system-badge': 'Clear the unread overlay on the Windows taskbar while this plugin is on.',
  'loading-quotes': 'Show a preset or custom quote in the vibecord button for a few seconds at startup. Discord keeps its own loading screen.',
  'call-timer': 'Show elapsed voice time beside the vibecord button during a call.',
  'read-all': 'Add a Read All button to mark unread channels and DMs as read. Restart Discord after enabling it so the plugin can learn your read state.',
  'who-reacted': 'List the people behind each reaction from Apps → Who Reacted. Inline avatars are available on Linux.',
  'anonymise-file-names': 'Give uploads random or timestamp names. Per-file switches are available on Linux.'
}
let plugins = []
let devices = []
let selected
let confirmUntil = 0
let noticeTimeout
let browseScroll = 0

function element(tag, text, className) {
  const node = document.createElement(tag)
  if (text !== undefined) node.textContent = text
  if (className) node.className = className
  return node
}

function toggle(name, checked, onChange) {
  const input = element('input')
  input.type = 'checkbox'
  input.role = 'switch'
  input.checked = checked
  input.setAttribute('aria-label', name)
  input.onchange = () => onChange(input.checked)
  return input
}

function state(plugin) {
  if (linux.has(plugin.id)) return element('span', 'Linux only', 'tag')
  if (plugin.faulted) {
    if (!plugin.fault?.can_restart) return element('span', 'Stopped', 'tag')
    const again = element('button', 'Start again')
    again.onclick = () => send('set_enabled', { plugin: plugin.id, enabled: true })
    return again
  }
  if (plugin.required) return element('span', 'Required', 'tag')
  return toggle(plugin.name, plugin.enabled, enabled => send('set_enabled', { plugin: plugin.id, enabled }))
}

function describe(plugin) {
  return descriptions[plugin.id] || plugin.description
}

function crash({ hook, message, can_restart }) {
  const next = can_restart ? '' : ' It stays off until Discord restarts.'
  return 'Stopped after a crash in ' + hook + (message ? ': ' + message : '') + '.' + next
}

function differs(value, fallback) {
  const comparable = item => JSON.stringify(Array.isArray(item) ? [...item].sort() : item)
  return comparable(value) !== comparable(fallback)
}

function browse() {
  const query = $('#search').value.toLowerCase().trim()
  const filter = $('#filter').value
  const grid = $('#grid')
  const rows = []
  for (const plugin of plugins) {
    if (filter === 'unsupported' && !linux.has(plugin.id)) continue
    if (filter === 'on' && (!plugin.enabled || plugin.faulted || linux.has(plugin.id))) continue
    if (filter === 'off' && (plugin.enabled || linux.has(plugin.id))) continue
    if (![plugin.name, plugin.id, describe(plugin)].some(text => text.toLowerCase().includes(query))) continue

    const row = element('article')
    const button = element('button')
    button.dataset.plugin = plugin.id
    button.append(element('b', plugin.name), element('small', describe(plugin)))
    button.onclick = () => {
      showPlugin(plugin.id)
    }
    row.append(button, state(plugin))
    rows.push(row)
  }
  grid.replaceChildren(...(rows.length ? rows : [element('p', 'No matching plugins.')]))
}

function settingRow(plugin, spec) {
  const row = element('div', undefined, 'row')
  const info = element('div')
  const label = spec.key.replaceAll(/[-_]/g, ' ').replace(/^./, c => c.toUpperCase())
  const save = value => send('set_value', { plugin: plugin.id, key: spec.key, value })
  const { kind, value } = spec

  info.append(element('strong', label), element('small', spec.description))
  row.append(info)
  if (kind.type === 'bool') {
    row.append(toggle(label, value, save))
  } else if (kind.type === 'list') {
    const choices = new Set(value)
    for (const option of kind.options) {
      const field = element('label', option.label, 'row')
      field.append(toggle(option.label, choices.has(option.value), checked => {
        if (checked) choices.add(option.value)
        else choices.delete(option.value)
        save([...choices])
      }))
      info.append(field)
    }
  } else if (kind.type === 'choice') {
    const select = element('select')
    select.setAttribute('aria-label', label)
    for (const option of kind.options) select.add(new Option(option.label, option.value))
    select.value = value
    select.onchange = () => save(select.value)
    row.append(select)
  } else {
    const numeric = kind.type === 'integer'
    const input = element(numeric ? 'input' : 'textarea')
    input.setAttribute('aria-label', label)
    input.autocomplete = 'off'
    input.spellcheck = false
    if (numeric) {
      Object.assign(input, { type: 'number', required: true, min: kind.min, max: kind.max })
      row.append(input)
    } else {
      info.append(input)
    }
    input.value = value
    const apply = element('button', 'Save')
    apply.onclick = () => {
      if (input.reportValidity()) save(numeric ? input.valueAsNumber : input.value)
    }
    input.onkeydown = event => {
      if (event.key === 'Enter' && (numeric || event.ctrlKey)) apply.click()
    }
    row.append(apply)
  }
  if (differs(value, kind.default)) {
    const reset = element('button', 'Default')
    reset.setAttribute('aria-label', 'Default ' + label)
    reset.onclick = () => save(kind.default)
    row.append(reset)
  }
  return row
}

function showPlugin(id) {
  if (!selected) browseScroll = $('#browse').scrollTop
  selected = id
  render()
  $('#details').scrollTop = 0
  $('#back').focus()
}

function render() {
  const plugin = plugins.find(item => item.id === selected)
  const enabled = id => plugins.some(item => item.id === id && item.enabled && !item.faulted)
  const count = plugins.filter(item => !linux.has(item.id) && item.enabled && !item.faulted).length
  $('#status').textContent = count + ' enabled'
  $('#read').hidden = !enabled('read-all')
  $('#devices').hidden = !enabled('platform-indicators') || selected === 'platform-indicators'
  $('#back').hidden = !plugin
  $('#details').hidden = !plugin
  $('#browse').hidden = Boolean(plugin)
  $('h1').textContent = plugin ? plugin.name : 'Vibecord'
  if (!plugin) return browse()
  const header = element('div', undefined, 'row')
  header.append(element('p', describe(plugin)), state(plugin))
  const rows = [element('h2', plugin.name), header]
  if (plugin.fault) rows.push(element('p', crash(plugin.fault)))
  if (plugin.id === 'platform-indicators' && plugin.enabled) {
    const people = element('div')
    people.id = 'people'
    rows.push(people)
  }
  if (!linux.has(plugin.id)) {
    for (const spec of plugin.settings) {
      if (!spec.shown) continue
      if (plugin.id === 'who-reacted' && spec.key === 'avatars') continue
      if (plugin.id === 'loading-quotes' && spec.key === 'discord_quotes') continue
      if (plugin.id === 'platform-indicators' && spec.key === 'places') {
        const input = toggle('Recent authors', spec.value.includes('messages'), checked => {
          const values = spec.value.filter(place => place !== 'messages')
          if (checked) values.push('messages')
          send('set_value', { plugin: plugin.id, key: spec.key, value: values })
        })
        const field = element('label', 'Show recent message authors', 'row')
        field.append(input)
        rows.push(field)
        continue
      }
      rows.push(settingRow(plugin, spec))
    }
  }
  $('#details').replaceChildren(...rows)
  renderDevices()
}

function renderDevices() {
  const people = $('#people')
  if (!people) return
  const rows = devices.map(person => {
    const row = element('div', undefined, 'row')
    row.append(element('b', person.name))
    for (const [platform, state] of person.devices) {
      const device = element('span', platform === 'embedded' ? 'console' : platform, 'device ' + state)
      device.title = state
      row.append(device)
    }
    return row
  })
  people.replaceChildren(...rows)
}

function showUpdate(update) {
  $('#updates').hidden = !update
  if (!update) return
  $('#automatic').checked = update.automatic
  $('#stage').textContent = update.description
  $('#update').hidden = !update.action
  $('#update').textContent = update.action || ''
}

function showSync(sync) {
  $('#sync').hidden = !sync
  $('#sync-state').textContent = sync || ''
}

function notice(text, error = false) {
  clearTimeout(noticeTimeout)
  if (text) noticeTimeout = setTimeout(() => notice(''), error ? 8500 : 5000)
  $('#notice').textContent = text
  $('#notice').classList.toggle('error', error)
}

$('#search').oninput = $('#filter').onchange = browse
$('#devices').onclick = () => showPlugin('platform-indicators')
$('#close').onclick = () => send('close')
$('#back').onclick = () => {
  const previous = selected
  selected = null
  render()
  $('#browse').scrollTop = browseScroll
  const row = Array.from(document.querySelectorAll('article button')).find(button => button.dataset.plugin === previous)
  const target = row || $('#devices')
  target.focus({preventScroll: true})
}
$('#inject').onchange = event => send('set_inject', { enabled: event.target.checked })
$('#automatic').onchange = event => send('set_automatic_updates', { enabled: event.target.checked })
$('#update').onclick = () => send('update')
$('#open-config').onclick = () => send('open_config')
$('#open-data').onclick = () => send('open_data')
$('#read').onclick = () => {
  if (Date.now() < confirmUntil) {
    confirmUntil = 0
    $('#read').textContent = 'Read All'
    send('read_all')
    return
  }
  confirmUntil = Date.now() + 5000
  $('#read').textContent = 'Confirm'
  notice('Mark all unread channels and DMs as read?')
  setTimeout(() => {
    if (Date.now() >= confirmUntil && confirmUntil) {
      $('#read').textContent = 'Read All'
      notice('')
    }
  }, 5050)
}
document.addEventListener('keydown', event => {
  if (event.key === 'Escape' && !event.isComposing) {
    if (selected) $('#back').click()
    else send('close')
  }
})
window.chrome.webview.addEventListener('message', ({ data }) => {
  if ('integrated' in data) {
    document.documentElement.classList.toggle('integrated', data.integrated)
    document.documentElement.style.setProperty('--header', data.header + 'px')
  }
  if (data.open) {
    selected = null
    confirmUntil = 0
    $('#read').textContent = 'Read All'
    notice('')
    render()
    $('#browse').scrollTop = 0
  }
  if ('devices' in data) {
    devices = data.devices || []
    renderDevices()
  }
  if ('call' in data) {
    $('time').hidden = !data.call
    $('time').textContent = data.call || ''
  }
  if ('inject' in data) $('#inject').checked = data.inject
  if ('update' in data) showUpdate(data.update)
  if ('sync' in data) showSync(data.sync)
  if (data.notice) notice(data.notice, data.notice.startsWith('Could not'))
  if (data.refusal) notice(data.refusal.detail || 'This change was refused.', true)
  if (data.plugins) {
    plugins = data.plugins.sort((a, b) => Number(linux.has(a.id)) - Number(linux.has(b.id)) || a.name.localeCompare(b.name))
    render()
  }
})
send('ready')
