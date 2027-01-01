unit Headers;

interface

procedure KeyUp;
function Size: Integer;
procedure Generate;

implementation

uses Lib;

procedure KeyUp;
{$IFDEF LINUX}
var
  Code: Byte;
{$ENDIF}
begin
  Translate(1);
end;

function Size: Integer; {$IFDEF HASINLINE}inline;{$ENDIF}
begin
  Result := Measure(1);
end;

procedure Generate;
{$IFDEF LLVM}
{$IFDEF LLVM_EXECUTE}
var
  Engine: Pointer;
{$ENDIF}
{$ENDIF}
begin
  Emit(1);
end;

end.
