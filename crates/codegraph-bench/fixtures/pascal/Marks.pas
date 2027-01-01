unit Marks;

interface

type
  TMarkList = class(TObjectList)
  protected
    function GetItem(Index: Integer): TObject;
    property OwnsObjects;
  public
    constructor Create;
    property Items[Index: Integer]: TObject read GetItem; default;
  end;

  TEditor = class(TCustomControl)
  published
    property Align;
    property Cursor default crIBeam;
    class property Tag;
    property Lines: TStrings read FLines;
    procedure Paint;
  end;

implementation

procedure TEditor.Paint;
begin
  Refresh(1);
end;

end.
