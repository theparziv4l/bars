export async function copyText(text) {
  if (window.isSecureContext && navigator.clipboard?.writeText) {
    await navigator.clipboard.writeText(text);
    return;
  }
  const ta = document.createElement('textarea');
  ta.value = text;
  ta.setAttribute('readonly', '');
  ta.style.position = 'fixed';
  ta.style.opacity = '0';
  ta.style.left = '-9999px';
  document.body.appendChild(ta);
  try {
    ta.select();
    const ok = document.execCommand('copy');
    if (!ok) {
      throw new Error('Copy failed');
    }
  } finally {
    ta.remove();
  }
}
