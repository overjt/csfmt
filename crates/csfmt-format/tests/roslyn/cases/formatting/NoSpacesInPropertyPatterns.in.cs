class C
{
    int IntProperty { get; set; }
    void M()
    {
        _ = this is {  IntProperty : 2 };
    }
}