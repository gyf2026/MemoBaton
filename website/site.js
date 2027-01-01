const byId = (id) => document.getElementById(id)
const root = document.documentElement
const pageTitle = document.title

function setLanguage(language) {
  root.lang = language
  document.title = language === 'zh' ? 'MemoBaton — 由你掌控，简单易用的个人记忆与上下文中心' : pageTitle
}

setLanguage(root.lang)
byId('lang').onclick = () => {
  setLanguage(root.lang === 'zh' ? 'en' : 'zh')
  const next = new URL(location.href)
  next.searchParams.set('lang', root.lang)
  if (location.protocol !== 'file:') history.replaceState(null, '', next)
}

const menu = byId('menu')
const navigation = byId('nav')
function toggleMenu(open) {
  menu.setAttribute('aria-expanded', String(open))
  navigation.classList.toggle('open', open)
}
menu.onclick = () => toggleMenu(!navigation.classList.contains('open'))
document.addEventListener('click', (event) => {
  if (!menu.contains(event.target)) toggleMenu(false)
})
document.addEventListener('keydown', (event) => {
  if (event.key === 'Escape' && navigation.classList.contains('open')) {
    toggleMenu(false)
    menu.focus()
  }
})

const viewer = byId('viewer')
const preview = viewer.querySelector('img')
for (const anchor of document.querySelectorAll('[data-preview]')) {
  anchor.onclick = (event) => {
    if (event.ctrlKey || event.metaKey || event.shiftKey || !viewer.showModal) return
    event.preventDefault()
    const caption = anchor.dataset.preview === 'gif'
      ? (root.lang === 'zh' ? '旅行日记项目交接演示' : 'Field Notes project handoff')
      : anchor.querySelector('img').alt
    byId('caption').textContent = caption
    byId('full').href = anchor.href
    preview.alt = caption
    preview.src = anchor.href
    viewer.showModal()
  }
}
byId('dismiss').onclick = () => viewer.close()
viewer.onclick = (event) => { if (event.target === viewer) viewer.close() }
viewer.onclose = () => preview.removeAttribute('src')

for (const row of document.querySelectorAll('.installCommand')) {
  const button = row.querySelector('button')
  const code = row.querySelector('code')
  const en = button.querySelector('[lang=en]')
  const zh = button.querySelector('[lang=zh]')
  let reset
  button.onclick = async () => {
    try {
      await navigator.clipboard.writeText(code.textContent)
      en.textContent = 'Copied'
      zh.textContent = '已复制'
    } catch {
      const range = document.createRange()
      range.selectNodeContents(code)
      const selection = window.getSelection()
      selection.removeAllRanges()
      selection.addRange(range)
      en.textContent = 'Copy selected text'
      zh.textContent = '请手动复制选中内容'
    }
    clearTimeout(reset)
    reset = setTimeout(() => {
      en.textContent = 'Copy command'
      zh.textContent = '复制命令'
    }, 2400)
  }
}
