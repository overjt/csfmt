class C
{
    void M()
    {
        var x = new object() switch
        {
            [var a] and [> 0] => 1,
            [1, 2] and [.., var b] => 2,
            _ => 0,
        };
    }
}