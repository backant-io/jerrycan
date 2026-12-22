// GraphQL in front of a jerrycan app. Each field is one REST call with the login of the client.
import { readFileSync } from 'node:fs'
import { createServer } from 'node:http'
import { EnvelopArmorPlugin } from '@escape.tech/graphql-armor'
import { loadGraphQLSchemaFromOpenAPI } from '@omnigraph/openapi'
import { GraphQLError, NoSchemaIntrospectionCustomRule, print } from 'graphql'
import { createYoga } from 'graphql-yoga'

const { APP_URL = 'http://127.0.0.1:8000', OPENAPI = 'openapi.json', HOST = '127.0.0.1', PORT = '4000', NODE_ENV } = process.env
const dev = NODE_ENV === 'development' // schema and GraphiQL are visible
const forwarded = ['authorization', 'cookie', 'x-api-key'] // no other header goes to the app
const maxCalls = 300 // REST calls for one GraphQL request
const maxParallel = 20 // REST calls at the same time for one GraphQL request
const maxBytes = 8 * 1024 * 1024 // all REST answers of one GraphQL request

const api = JSON.parse(readFileSync(OPENAPI, 'utf8'))
for (const methods of Object.values(api.paths))
  for (const method of Object.keys(methods))
    if (methods[method]['x-graphql'] === false || (method !== 'get' && !methods[method].security)) delete methods[method] // these stay REST only, also public writes (login, webhook)

async function inTurn(context, call) {
  if (context.running >= maxParallel) await new Promise(start => context.waiting.push(start))
  else context.running++
  try { return await call() } finally { context.waiting.length ? context.waiting.shift()() : context.running-- }
}

async function text(answer, context) {
  const parts = []
  for await (const part of answer.body ?? []) {
    if ((context.bytes += part.length) > maxBytes) throw new GraphQLError('The answers of the REST calls are too large.', { extensions: { code: 'TOO_MUCH_DATA' } })
    parts.push(part)
  }
  return Buffer.concat(parts).toString() || null
}

async function rest(url, init, context, info) {
  // An empty key makes the address of the list, and the loader then shows the first row of the list. Give null.
  const template = print(info.parentType.getFields()[info.fieldName].astNode).match(`${init.method}: "([^"]*)"`)[1]
  if (!new RegExp(template.replace(/\{[^}]*\}/g, '[^/]+') + '$').test(new URL(url).pathname))
    return info.path.prev ? Response.json([]) : Response.json({ code: 'JC0404', message: 'not found' }, { status: 404 })

  if (init.method !== 'GET') context.gets.clear() // a write makes the old answers invalid
  let answer = context.gets.get(url)
  if (!answer) {
    if (++context.calls > maxCalls) throw new GraphQLError('The query needs too many REST calls.', { extensions: { code: 'TOO_MANY_CALLS' } })
    const headers = { ...init.headers }
    for (const name of forwarded) if (context.request.headers.has(name)) headers[name] = context.request.headers.get(name)
    answer = inTurn(context, async () => {
      const r = await fetch(url, { ...init, headers, redirect: 'manual', signal: AbortSignal.timeout(10_000) })
      return [await text(r, context), { status: r.status, headers: r.headers }]
    })
    if (init.method === 'GET') context.gets.set(url, answer)
  }
  return new Response(...(await answer))
}

const cause = error => (error?.originalError ? cause(error.originalError) : error)
const yoga = createYoga({
  schema: await loadGraphQLSchemaFromOpenAPI('app', { source: api, endpoint: APP_URL + (api.servers?.[0]?.url ?? ''), fetch: rest }),
  context: () => ({ calls: 0, bytes: 0, gets: new Map(), running: 0, waiting: [] }),
  cors: false, multipart: false, landingPage: false, graphiql: dev, maxRequestBodySize: 100_000,
  plugins: [
    EnvelopArmorPlugin(), // depth 6, tokens 1000, aliases 15, no field suggestions
    {
      onRequest({ request, url, endResponse }) {
        const json = request.method === 'OPTIONS' || (request.method === 'POST' && request.headers.get('content-type')?.startsWith('application/json'))
        if (!dev && !json && url.pathname !== '/health') endResponse(new Response(null, { status: 415 })) // a form of a foreign page cannot send JSON
      },
      onValidate({ addValidationRule }) { if (!dev) addValidationRule(NoSchemaIntrospectionCustomRule) }
    }
  ],
  maskedErrors: {
    // An error of the app keeps its text, status and code, but a 5xx has no text of the app. The address, the headers and the body stay here.
    maskError(error, message) {
      const { status, body: answer } = error?.extensions?.response ?? {}
      const body = status >= 500 ? { code: answer?.code, message: 'internal error' } : answer
      const own = status === undefined && cause(error)?.name === 'GraphQLError' // an error of GraphQL, for example a limit
      return new GraphQLError(body?.message ?? (own ? error.message : message), {
        nodes: error?.nodes, source: error?.source, positions: error?.positions, path: error?.path,
        extensions: { code: body?.code || (own && error.extensions?.code) || 'INTERNAL_SERVER_ERROR', status, details: body?.details }
      })
    }
  }
})
createServer(yoga).listen(+PORT, HOST, () => console.log(`GraphQL: http://${HOST}:${PORT}/graphql`))
