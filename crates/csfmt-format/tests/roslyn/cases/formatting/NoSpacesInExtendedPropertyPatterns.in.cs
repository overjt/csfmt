class C
{
    C CProperty { get; set; }
    int IntProperty { get; set; }
    void M()
    {
        _ = this is {  CProperty . IntProperty : 2 };
    }
}