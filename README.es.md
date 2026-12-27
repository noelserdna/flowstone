<p align="center">
  <img src="assets/banner.jpg" alt="Una gota de agua cae sobre una colada de piedra ámbar hecha de láminas finas, dentro de una cueva azul oscuro" width="100%">
  <br><img src="assets/banner.svg" alt="Flowstone: lo escrito se deposita en capas y nada se modifica en su sitio" width="100%">
</p>

<p align="center">
  <img alt="Licencia: Apache-2.0" src="https://img.shields.io/badge/license-Apache--2.0-101B30">
  <img alt="Rust 1.92" src="https://img.shields.io/badge/rust-1.92-D9954A">
  <img alt="Estado: investigación, sin auditar" src="https://img.shields.io/badge/status-research%2C%20not%20audited-3C6C94">
</p>

<p align="center">
  <b>Lo escrito se deposita en capas. Nada se modifica en su sitio.</b><br>
  <a href="README.md">English</a> · <a href="docs/design.md">Notas de diseño (en inglés)</a> · <a href="#nombre">Por qué «Flowstone»</a>
</p>

---

Muchos programas escriben dos cosas muy distintas en el mismo disco. Su **diario** tiene que estar en disco antes de poder
contestar, y cada espera ahí es una espera para todos los demás. Su **estado** es mucho mayor, pero puede ir un segundo por
detrás, porque el diario permite rehacerlo. Casi todos los almacenes tratan lo segundo como si fuera lo primero, y lo
paga el diario.

**Flowstone** es un pequeño almacén de clave y valor, embebido, para ese segundo trabajo. Escribe poco, escribe seguido y
escribe a un ritmo limitado, para no hacer esperar a quien comparte el disco.

> **Estado.** Versión 0.1, código de investigación. No está auditado, no ha funcionado días seguidos y nunca ha pasado por un
> corte de luz de verdad. No lo uses para datos que no puedas rehacer desde otro sitio.

## Cómo funciona

- **Un registro.** `flush` añade todo lo escrito desde la vez anterior como un solo apunte con su suma de comprobación. Tras
  una caída, ese apunte está entero o no está.
- **Los valores grandes no se mueven.** Los de 16 KB o más se escriben una vez en su propio fichero y no se vuelven a copiar.
- **Tablas.** Cuando se junta bastante en memoria, otro hilo lo escribe como una tabla ordenada que ya no cambia. Lo que nació
  y murió entretanto no llega a ella. Las tablas parecidas se juntan de cuatro en cuatro.
- **Un índice** dice qué ficheros valen. Se cambia de golpe, poniendo un fichero nuevo encima del anterior.
- **Compresión.** El registro, los valores grandes y los bloques de tabla pasan por `zstd` nivel 1, cada trozo solo si ahorra
  al menos un octavo. La suma es de lo guardado y se mira antes de descomprimir nada.
- **Un ritmo.** Lo que se escribe de fondo se parte en trozos pequeños y se reparte en el tiempo, para que los `fsync` de los
  demás sigan siendo cortos.

El formato, el orden de las escrituras y por qué aguanta un corte están en las [notas de diseño](docs/design.md).

## Qué hemos medido

Medido el 27 de diciembre de 2026 con una carga parecida a la de un ledger, en un servidor con disco virtual compartido:
168.000 transacciones, 60 segundos por pasada y un volcado por segundo.

| | Antes de comprimir | Flowstone 0.1 | RocksDB ajustado | RocksDB de fábrica |
|---|---|---|---|---|
| Escrito en disco por transacción | 10,0 KB | **4,3 KB** | 4,4 KB | 12,7 KB |

Conviene leerlo con cuidado:

- **RocksDB y Flowstone 0.1 no se midieron uno contra otro.** Cada uno se comparó, en tres vueltas alternadas, con la misma
  versión sin comprimir. Según la regla que habíamos escrito antes, RocksDB ajustado **ganó** a esa versión, y por eso se
  añadió la compresión. La tabla dice que lo hemos alcanzado, no que hayamos ganado.
- Comprimir cuesta procesador: entre un 1 % y un 8 % más en todo el proceso que sin comprimir.
- La primera versión con compresión **no pasó** nuestro propio listón, por el procesador. Esta es la segunda.
- Al crecer de vacío a 4 GB de datos que no se comprimen, la versión sin comprimir escribió cada byte 3,06 veces, y RocksDB
  ajustado 3,43. Fue una sola pasada y no se ha repetido con compresión.
- Estas cifras se tomaron justo antes de empaquetar el código como este crate, con el mismo algoritmo. No se han repetido
  con la versión empaquetada.
- Es una sola carga, la nuestra. La tuya será distinta.

## Qué no hace

- **Un solo proceso a la vez, y en Unix.** No hay servidor, ni SQL, ni más transacciones que un lote que entra entero o no
  entra.
- **`write` no es duradero hasta que vuelve `flush`.** Entre los dos, una caída pierde el lote. Lleva tu propio diario.
- **Los valores grandes borrados no devuelven su sitio.** Le va bien a un ledger, que guarda su historia, y mal a datos que se
  sobrescriben mucho.
- **Lo reciente está en memoria** hasta que llega a una tabla: con carga, cuenta con cientos de megabytes.
- **Leer estados mucho mayores que la memoria** está sin medir.

Si necesitas un almacén general y maduro, usa [RocksDB](https://rocksdb.org/).

## Cómo se prueba

- Cada respuesta se compara con un modelo en memoria mientras escribe, vuelca, junta tablas y se vuelve a abrir.
- El disco se corta en **cada paso** de cada escritura, y al abrirlo tiene que quedar en un estado que existió.
- Se daña **cada byte** del registro, de las tablas y del índice, uno a uno. Tiene que notarse, nunca contestar mal. En el
  fichero de los valores grandes, cada byte del comprimido y uno de cada siete del resto.
- Se meten errores a propósito, y las pruebas tienen que cazarlos.

## Nombre

*Flowstone* es la colada: la roca que deja el agua al resbalar por la pared de una cueva, lámina sobre lámina. Nadie la talla.
Solo crece, y al cortarla se ve su historia entera y en orden. Así trata este almacén el disco.

## Licencia

Apache License 2.0. Ver [LICENSE](LICENSE).

## Agradecimientos

Las ideas no son nuevas, y estas son en las que se apoya: los árboles LSM,
[WiscKey](https://www.usenix.org/conference/fast16/technical-sessions/presentation/lu) (guardar aparte los valores grandes),
[SILK](https://www.usenix.org/conference/atc19/presentation/balmau) (que lo de fondo no estorbe),
[RocksDB](https://rocksdb.org/) como listón y [zstd](https://facebook.github.io/zstd/).
