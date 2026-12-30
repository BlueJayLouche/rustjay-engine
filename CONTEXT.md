# rustjay-engine

The language of live visual performance, spatial composition, and output mapping shared by rustjay applications.

## Language

**Editor View**:
An interactive camera view of a Spatial Scene hosted in the application's editing interface. Its cameras and gizmos are for authoring and do not become show Camera Outputs.

**Show**:
The complete live performance setup, comprising the mixer Scene, one Spatial Scene, and the routing of camera and LED outputs.

**Camera Output**:
A named camera view of a Spatial Scene whose rendered image can be routed into the surrounding Show.

**Spatial Coordinates**:
Positions in a Spatial Scene are measured in metres in a right-handed, Y-up coordinate system. +X points stage right, +Y points up, and +Z points toward the audience.

**Show Clock**:
The single timeline and tempo authority for a Show, owned by rustjay and supplied to the Spatial Scene. Camera and Spatial Probe results refer to the same originating frame.

**Scene**:
The arrangement of visual sources, layers, effects, modulation, and mix settings in a show. A Scene has no inherent spatial geometry.
_Avoid_: Spatial Scene

**Spatial Scene Document**:
The versioned, persistent representation of a Spatial Scene, including authored components, stable identities, Fixture patches, and asset references. Runtime rendering resources and load failures never replace its authored content.

**Spatial Scene**:
A general-purpose three-dimensional arrangement of content, geometry, cameras, and fixtures. It exists independently of any particular output.
_Avoid_: World, 3D Scene

**Spatial Parameter**:
A continuously controllable numeric property of a Spatial Object, identified by the object's stable UUID rather than its runtime entity ID or display name. Spatial Parameters participate in the Show's normal control and modulation systems.

**Spatial Edit**:
An atomic, undoable change to authored spatial state, such as a structural command or one completed editing gesture. Continuous external modulation is not a Spatial Edit.

**Spatial Object**:
An object in a Spatial Scene, such as a mesh, camera, Fixture, or Volumetric Content. Spatial Objects form a hierarchy and are edited through their components rather than through a separate dataflow graph.

**Fixture Profile**:
The complete ordered channel layout of a Fixture: its repeated per-probe colour channels plus any Fixture-wide controls. A Fixture is patched as a whole and is not split across DMX universes.

**Fixture**:
A physical lighting device containing one or more independently controlled pixels. Its Spatial Probes have a stable order that determines channel assignment independently of their positions. A Fixture may remain unpatched and previewable, or be patched to at most one DMX Output.

**Surface Input**:
A rustjay texture used by the material of a mesh in a Spatial Scene.

**Projected Volumetric Input**:
A rustjay texture mapped through three-dimensional space so Volumetric Content can evaluate it at Spatial Probe positions.

**Spatial Probe**:
The positioned sampling point for one independently controlled pixel of a Fixture. It evaluates Volumetric Content to obtain a colour and, unlike a camera, does not render visible surfaces or depend on a viewing direction.

**Volumetric Content Stack**:
The explicit ordering of Volumetric Content used when several objects contribute at one Spatial Probe. Each object contributes with opacity and a blend mode; the transform hierarchy does not determine this order.

**Volumetric Content**:
Content that defines colour throughout a three-dimensional region rather than only on a surface. Its colour at any participating position can be sampled by a Spatial Probe.
_Avoid_: 3D content

**DMX Output**:
A protocol, destination, refresh rate, and colour-processing configuration driving a set of patched Fixtures. It is independent of their LED Volume membership.

**Port**:
One output of a pixel controller, driving a chain of Fixtures. The Fixtures on a Port are patched one after another, and the next Port starts at channel 1 of the next DMX universe.

**LED Volume**:
The physical arrangement of LED fixtures within a Spatial Scene, together with the region in which their content is sampled.
_Avoid_: 3D canvas
