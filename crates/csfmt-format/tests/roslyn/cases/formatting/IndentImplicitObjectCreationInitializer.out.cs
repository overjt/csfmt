
class C
{
    public string Name { get; set; }
    public static C Create1(string name)
        => new C()
        {
            Name = name
        };
    public static C Create2(string name)
        => new()
        {
            Name = name
        };
}