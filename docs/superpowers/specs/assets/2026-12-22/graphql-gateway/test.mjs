// One nested query on the reference app. Usage: node test.mjs <app url> <gateway url>
import assert from 'node:assert/strict'
const [app = 'http://127.0.0.1:8000', gateway = 'http://127.0.0.1:4000'] = process.argv.slice(2)
const post = async (url, body, token) => {
  const headers = { 'content-type': 'application/json', ...(token && { authorization: `Bearer ${token}` }) }
  const answer = await fetch(url, { method: 'POST', headers, body: JSON.stringify(body) })
  return answer.json()
}
const graphql = (query, token) => post(gateway + '/graphql', { query }, token)
for (const url of [app + '/workspaces/', gateway + '/health'])
  for (let i = 0; !(await fetch(url).catch(() => null)); i++) { assert(i < 120, url + ' does not answer'); await new Promise(r => setTimeout(r, 500)) }

const user = { email: 'gateway@example.com', password: 'long-enough-1234' }
await post(app + '/users/register', { ...user, role: 'user' })
const { token } = await post(app + '/users/login', user)
const { id } = await post(app + '/workspaces/', { name: 'Acme', plan: 'trial', seat_limit: 10 }, token)
for (const phone of ['+1', '+2']) await post(app + '/leads/', { workspace_id: id, phone, name: phone, status: 'new' }, token)

const workspace = { name: 'Acme', members: [{ role: 'owner' }] }
assert.deepEqual(await graphql('{ list_leads { name workspace { name members { role } } } }', token), { data: { list_leads: [{ name: '+1', workspace }, { name: '+2', workspace }] } })
assert.equal((await graphql('{ list_leads { name } }')).errors[0].extensions.code, 'JC0401') // no login
assert.equal((await graphql(`mutation { remove_workspace_member(workspace_id: ${id}, user_id: "") }`, token)).errors[0].extensions.code, 'JC0404') // an empty key calls no other route
console.log('PASS')
